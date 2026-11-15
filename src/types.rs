// Conditional compilation for using loom.
#[cfg(loom)]
pub(crate) use loom::hint::spin_loop;
#[cfg(loom)]
pub(crate) use loom::sync::atomic::{fence, AtomicPtr, AtomicUsize, Ordering};
#[cfg(loom)]
pub(crate) use loom::sync::Arc;

#[cfg(not(loom))]
pub(crate) use std::hint::spin_loop;
#[cfg(not(loom))]
pub(crate) use std::sync::atomic::{fence, AtomicPtr, AtomicU16, AtomicUsize, Ordering};
#[cfg(not(loom))]
pub(crate) use std::sync::Arc;

// Wrap Mutex since loom and parking_lot have different APIs (loom poisons on error).
#[cfg(loom)]
pub(crate) type InnerMutex<T> = loom::sync::Mutex<T>;
#[cfg(loom)]
pub(crate) type MutexGuard<'a, T> = loom::sync::MutexGuard<'a, T>;
#[cfg(not(loom))]
pub(crate) type InnerMutex<T> = parking_lot::Mutex<T>;
#[cfg(not(loom))]
pub(crate) type MutexGuard<'a, T> = parking_lot::MutexGuard<'a, T>;

#[derive(Default)]
pub(crate) struct Mutex<T> {
    inner: InnerMutex<T>,
}

impl<T> Mutex<T> {
    pub fn lock(&self) -> MutexGuard<'_, T> {
        #[cfg(loom)]
        return self.inner.lock().unwrap();
        #[cfg(not(loom))]
        return self.inner.lock();
    }

    pub fn new(t: T) -> Mutex<T> {
        Mutex {
            inner: InnerMutex::new(t),
        }
    }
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
        #[cfg(not(loom))]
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

// Loom only sees memory accesses made through its own types, but the tables'
// data is in a std `UnsafeCell`, guarded by the primitives' own counters. On its
// own, loom can't tell if a reader and the writer use the same table at once,
// which is exactly the race the counters exist to prevent. `TrackedCell` makes
// the accesses visible: the data can only be reached through `read` or
// `write`, which return a handle that loom tracks from creation until `end`.
// Loom fails the model if a read and a write of the same cell aren't ordered
// by happens-before.
//
// The data itself stays in a std `UnsafeCell`, and the handles hold a plain
// `&T` or `&mut T`, so the code that reads and writes it is the same under
// loom as outside it. Loom only gets a `()` cell next to the data, which marks
// when each access starts and ends. Outside loom that cell is absent, and a
// handle is just the reference.

/// Data that readers and the writer share, synchronized by the caller.
pub(crate) struct TrackedCell<T> {
    data: std::cell::UnsafeCell<T>,
    #[cfg(loom)]
    access: loom::cell::UnsafeCell<()>,
}

/// Shared access to a `TrackedCell`'s data, from `TrackedCell::read` to `end`.
pub(crate) struct TrackedRef<'a, T> {
    data: &'a T,
    #[cfg(loom)]
    access: Option<loom::cell::ConstPtr<()>>,
}

/// Exclusive access to a `TrackedCell`'s data, from `TrackedCell::write` to
/// `end`.
pub(crate) struct TrackedMut<'a, T> {
    data: &'a mut T,
    #[cfg(loom)]
    access: Option<loom::cell::MutPtr<()>>,
}

impl<T> TrackedCell<T> {
    pub(crate) fn new(data: T) -> TrackedCell<T> {
        TrackedCell {
            data: std::cell::UnsafeCell::new(data),
            #[cfg(loom)]
            access: loom::cell::UnsafeCell::new(()),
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
            // SAFETY: The caller guarantees no writes overlap this read.
            data: unsafe { &*self.data.get() },
            #[cfg(loom)]
            access: Some(self.access.get()),
        }
    }

    /// # Safety
    ///
    /// No other handle of this cell may be in use until the returned handle's
    /// `end`.
    #[track_caller]
    pub(crate) unsafe fn write(&self) -> TrackedMut<'_, T> {
        TrackedMut {
            // SAFETY: The caller guarantees this is the only access.
            data: unsafe { &mut *self.data.get() },
            #[cfg(loom)]
            access: Some(self.access.get_mut()),
        }
    }
}

// Loom also records an access when a read or write ends, so `end` must come
// before the data is handed to the other side (the reader counter is released,
// or the tables are swapped), not when the guard's fields are dropped after.
#[cfg_attr(
    not(loom),
    expect(clippy::unused_self, reason = "only used under loom")
)]
impl<T> TrackedRef<'_, T> {
    pub(crate) fn end(&mut self) {
        #[cfg(loom)]
        {
            self.access = None;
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
            self.access = None;
        }
    }
}

impl<T> std::ops::Deref for TrackedRef<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.data
    }
}

impl<T> std::ops::Deref for TrackedMut<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.data
    }
}

impl<T> std::ops::DerefMut for TrackedMut<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.data
    }
}

#[cfg(loom)]
#[expect(
    clippy::non_send_fields_in_send_ty,
    reason = "the only non-Send part is a raw pointer that is never dereferenced"
)]
// SAFETY: Outside loom, `TrackedRef` is just a `&T`, which is `Send` when
// `T: Sync`. Under loom it also holds a `ConstPtr`, which is only `!Send`
// because it wraps a raw pointer. That pointer is never dereferenced (it
// points to `()`); it's only held as loom's marker for the access. Ending the
// access on another thread is fine, loom records it on that thread. This
// keeps `sync::AsLockReadGuard` `Send` under loom.
unsafe impl<T: Sync> Send for TrackedRef<'_, T> {}
#[cfg(loom)]
// SAFETY: As for `Send`: like `&T`, and the pointer is never dereferenced.
unsafe impl<T: Sync> Sync for TrackedRef<'_, T> {}

/// A `fence(SeqCst)` under loom, nothing otherwise.
///
/// `sync::AsLock`'s reader/writer handshake relies on its `SeqCst` accesses
/// forming one total order (see `sync::AsLock::read`). Loom models `SeqCst`
/// accesses as `AcqRel` (see its README), under which each side can miss the
/// other's write, so it reports races that can't happen. It does model `SeqCst`
/// fences, so the handshake places one between each side's write and its read:
/// a stand-in loom can check for the ordering the real code gets from its
/// accesses.
#[inline]
pub(crate) fn loom_seq_cst_fence() {
    #[cfg(loom)]
    fence(Ordering::SeqCst);
}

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
        // claimed this index in between; if so, rescan. Relaxed is enough since
        // this only guides placement and doesn't guard any data.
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
    static THREAD_INDEX: usize = NEXT_THREAD_INDEX.fetch_add(1, Ordering::Relaxed);
}
#[cfg(loom)]
pub(crate) fn thread_index() -> usize {
    THREAD_INDEX.with(|i| *i)
}

#[cfg(all(test, not(loom)))]
mod thread_index_test {
    use super::*;

    fn table(counts: &[u16]) -> Vec<AtomicU16> {
        counts.iter().map(|c| AtomicU16::new(*c)).collect()
    }

    fn counts(table: &[AtomicU16]) -> Vec<u16> {
        table.iter().map(|c| c.load(Ordering::Relaxed)).collect()
    }

    #[test]
    fn claims_lowest_free_index() {
        let table = table(&[0, 0, 0]);
        assert_eq!(claim_thread_index(&table), 0);
        assert_eq!(claim_thread_index(&table), 1);
        assert_eq!(claim_thread_index(&table), 2);
        assert_eq!(counts(&table), [1, 1, 1]);
    }

    #[test]
    fn reuses_released_index() {
        let table = table(&[1, 1, 1]);
        release_thread_index(&table, 1);
        assert_eq!(claim_thread_index(&table), 1);
        assert_eq!(counts(&table), [1, 1, 1]);
    }

    #[test]
    fn spreads_when_full() {
        let table = table(&[2, 1, 2, 1]);
        assert_eq!(claim_thread_index(&table), 1);
        assert_eq!(claim_thread_index(&table), 3);
        assert_eq!(claim_thread_index(&table), 0);
        assert_eq!(counts(&table), [3, 2, 2, 2]);
    }

    #[test]
    #[should_panic(expected = "every AsLock thread index is full")]
    fn saturated() {
        claim_thread_index(&table(&[u16::MAX, u16::MAX]));
    }

    #[test]
    fn released_on_thread_exit() {
        // A table of its own, since tests run in parallel and every thread that
        // reads a lock claims an index from the global one.
        static TABLE: [AtomicU16; 4] = [const { AtomicU16::new(0) }; 4];
        std::thread_local! {
            static INDEX: ThreadIndex = ThreadIndex::claim(&TABLE);
        }

        let index = std::thread::spawn(|| {
            let index = INDEX.with(|i| i.index);
            assert_eq!(counts(&TABLE), [1, 0, 0, 0]);
            index
        })
        .join()
        .unwrap();
        assert_eq!(index, 0);
        // Thread locals are destroyed before `join` returns.
        assert_eq!(counts(&TABLE), [0, 0, 0, 0]);
    }
}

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
/// ```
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
pub trait UpdateTables<'a, T, R> {
    fn apply_first(&mut self, table: &'a mut T) -> R;

    /// There is no default implementation that calls `apply_first`, because
    /// `apply_second` can't carry the `'a` lifetime: every update would then
    /// have its own type, and the stored updates waiting to be replayed could
    /// not be kept in a single list.
    fn apply_second(self, table: &mut T);
}
