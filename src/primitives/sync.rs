//! How do readers and writers coordinate which table is active and which is
//! standby?
//! - Each table holds a count for how many read guards it currently has.
//! - A write guard is only created when the standby table has 0 readers.
//! - A write guard holds a mutex lock, so there can only be 1 at a time.
//! - The tables are swapped when a write guard is dropped.
//!
//! The handshake is therefore the reader's announcement racing against a write
//! drop's swap. In detail the reader:
//! 1. Loads the active table.
//! 2. Increments its readers count.
//! 3. Loads the active table to check it wasn't swapped between 1 & 2.
//! 4. If swapped, decrement and go back to 1 (hence lock-free not wait-free).
//!
//! Atomic orderings are validated with loom, see `tests/README.md`. Each
//! table's read counter is sharded to minimize cores contending over a
//! counter.
#[cfg(any(loom, miri))]
use crate::coverage;
use crate::types::*;
use std::fmt;
use std::marker::PhantomData;
use std::num::NonZeroUsize;
use std::sync::OnceLock;

/// Updates applied to the standby table, waiting to be replayed on the other.
type OpsToReplay<T> = Vec<Box<dyn FnOnce(&mut T) + Send>>;

/// The panic message of `write` (and of `update_tables`) on a poisoned lock.
const POISONED: &str =
    "AsLock is poisoned: an update panicked partway through, so the two tables may differ";

/// The writer's state, behind the lock that keeps writes single threaded.
struct Writer<T> {
    /// The table write guards update. Freed, with the active table, when the
    /// `AsLock` is dropped.
    standby: *mut Table<T>,

    ops_to_replay: OpsToReplay<T>,

    /// Set while an update is applied to a table, so it stays set only if the
    /// update panicked, possibly leaving the tables different. The write guard
    /// then doesn't swap the tables, and every later `write` panics.
    poisoned: bool,
}

// SAFETY: `Writer` owns `standby` like the `Box<Table<T>>` it came from, so it
// is `Send` under the same condition.
unsafe impl<T> Send for Writer<T> where Table<T>: Send {}

/// Number of reader shards used when `available_parallelism` can't tell how
/// many cores there are.
const FALLBACK_NUM_SHARDS: usize = 8;

/// More shards than thread indices could never be used.
const MAX_NUM_SHARDS: usize = NUM_THREAD_INDICES;
const _: () = assert!(MAX_NUM_SHARDS.is_power_of_two());

/// Most read guards a single shard counts before `read` panics, so that a count
/// never wraps to 0 under live guards. The half of the range above the limit
/// absorbs increments from threads racing to the same check.
const MAX_READERS_PER_SHARD: usize = usize::MAX / 2;

/// Pads and aligns a value to a cache line, so that values updated by different
/// threads don't contend on one line (false sharing). Sizes match
/// `crossbeam_utils::CachePadded`.
#[cfg_attr(
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "powerpc64"
    ),
    repr(align(128))
)]
#[cfg_attr(
    not(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "powerpc64"
    )),
    repr(align(64))
)]
struct CachePadded<T>(T);

/// One of the two tables, along with a count of the readers using it.
struct Table<T> {
    /// Number of read guards on this table, split over shards so readers on
    /// different threads don't contend on one cache line. The writer waits
    /// until every shard of the standby table is 0 before mutating `data`.
    readers: Box<[CachePadded<AtomicUsize>]>,
    data: TrackedCell<T>,
}

impl<T> Table<T> {
    /// `num_shards` must already be normalized (see `normalize_num_shards`).
    fn new(data: T, num_shards: usize) -> Table<T> {
        assert!(
            num_shards.is_power_of_two() && num_shards <= MAX_NUM_SHARDS,
            "invalid num_shards: {num_shards}"
        );
        Table {
            readers: (0..num_shards)
                .map(|_| CachePadded(AtomicUsize::new(0)))
                .collect(),
            data: TrackedCell::new(data),
        }
    }
}

/// Struct for holding tables that can be interacted with like an `RwLock`,
/// including being shared across threads/tasks via Arc (as opposed to the
/// unsync version which requires independent copies per thread/task).
///
/// Readers announce themselves on one of several cache padded counters
/// (shards), picked per thread, so that reads scale with the number of cores.
/// By default there is one shard per core (see `with_shards`).
///
/// # Sharing large entries
///
/// Both tables hold a copy of the data. If the entries are large, wrap them in
/// an `Arc` so both tables share 1 copy. Replace the `Arc` in the table instead
/// of mutating the shared value, since the update runs once per table.
///
/// ```
/// use active_standby::sync::AsLock;
/// use std::sync::Arc;
///
/// let table = AsLock::new(vec![Arc::new(1)]);
/// let two = Arc::new(2);
/// table.write().update_tables_closure(move |table| table[0] = Arc::clone(&two));
/// assert_eq!(*table.read()[0], 2);
/// ```
pub struct AsLock<T> {
    // The table readers use, swapped by write guards on drop. Padded so that
    // the writer's updates to neighboring fields (e.g. locking `writer`) don't
    // invalidate the line under readers.
    active_table: CachePadded<AtomicPtr<Table<T>>>,

    /// Keeps writes single threaded. Updates are replayed on the other table in
    /// the next `write`, not on drop, to give readers time to leave it.
    writer: Mutex<Writer<T>>,

    // The table the writer is waiting for readers to leave, or 0, for
    // `writer_waits_on_this_thread`. A std atomic, outside loom's models.
    #[cfg(debug_assertions)]
    waiting_on: std::sync::atomic::AtomicUsize,

    // `Send`/`Sync` only when `RwLock<T>` would be. Without this, `AsLock`
    // would be `Sync` whenever `T: Send`.
    _send_sync_like_rwlock: PhantomData<std::sync::RwLock<T>>,
}

/// Guard used for reading the active table. Holding one across an `.await`
/// (or for a long time in general) blocks the writer from taking the next
/// write guard.
pub struct AsLockReadGuard<'r, T> {
    data: TrackedRef<'r, T>,
    // The shard incremented in `read`, decremented on drop.
    counter: &'r AtomicUsize,

    // `!Send`, like std's read guards, so that a thread waiting on its own
    // guard can be detected rather than deadlocking. Still `Sync` when
    // `T: Sync`.
    _not_send: PhantomData<std::sync::MutexGuard<'static, ()>>,
}

/// Guard used for updating the tables.
pub struct AsLockWriteGuard<'w, T> {
    // Swapped with `Writer::standby` on drop.
    active_table: &'w AtomicPtr<Table<T>>,

    // The standby table's data. No reader uses it until the swap in `drop`.
    data: TrackedMut<'w, T>,

    writer: MutexGuard<'w, Writer<T>>,
}

/// Default number of shards: the number of cores, or `FALLBACK_NUM_SHARDS` if
/// that is unknown. Cached since `available_parallelism` can be slow (on Linux
/// it reads cgroup files).
fn default_num_shards() -> usize {
    static NUM_SHARDS: OnceLock<usize> = OnceLock::new();
    *NUM_SHARDS.get_or_init(|| {
        std::thread::available_parallelism().map_or(FALLBACK_NUM_SHARDS, NonZeroUsize::get)
    })
}

/// Clamp to `[1, MAX_NUM_SHARDS]` and round up to a power of two, so a shard
/// can be picked with a mask instead of a division.
fn normalize_num_shards(num_shards: usize) -> usize {
    num_shards.clamp(1, MAX_NUM_SHARDS).next_power_of_two()
}

impl<T> AsLock<T> {
    /// Create an `AsLock`. t1 & t2 must be identical; this is left to the
    /// caller to enforce.
    ///
    /// Uses one reader shard per core.
    pub fn from_identical(t1: T, t2: T) -> AsLock<T> {
        Self::from_identical_with_shards(t1, t2, default_num_shards())
    }

    /// Like `from_identical`, but with `num_shards` reader shards per table
    /// (clamped to `[1, 1024]` and rounded up to a power of two).
    ///
    /// More shards means less contention between concurrent readers, at the
    /// cost of memory (one cache line per shard per table) and a slower
    /// `write`, which checks every shard. The default, one shard per core,
    /// suits most uses; fewer shards may make sense when creating many small
    /// locks.
    pub fn from_identical_with_shards(t1: T, t2: T, num_shards: usize) -> AsLock<T> {
        let num_shards = normalize_num_shards(num_shards);
        AsLock {
            active_table: CachePadded(AtomicPtr::new(Box::into_raw(Box::new(Table::new(
                t1, num_shards,
            ))))),
            writer: Mutex::new(Writer {
                standby: Box::into_raw(Box::new(Table::new(t2, num_shards))),
                ops_to_replay: Vec::new(),
                poisoned: false,
            }),
            #[cfg(debug_assertions)]
            waiting_on: std::sync::atomic::AtomicUsize::new(0),
            _send_sync_like_rwlock: PhantomData,
        }
    }

    /// Whether the writer is waiting for a guard this thread holds, so that
    /// waiting for the writer would deadlock. Only known in debug builds.
    #[cfg(debug_assertions)]
    fn writer_waits_on_this_thread(&self) -> bool {
        // A stale value can't match our guards: those on the table it names
        // were taken after the swap that followed the writer clearing it.
        let table = self.waiting_on.load(std::sync::atomic::Ordering::SeqCst);
        table != 0 && holds_read_guard(|_, guard_table| guard_table == table)
    }

    #[cfg(not(debug_assertions))]
    #[expect(clippy::unused_self, reason = "only known in debug builds")]
    fn writer_waits_on_this_thread(&self) -> bool {
        false
    }

    /// The number of reader shards per table.
    pub fn num_shards(&self) -> usize {
        // SAFETY: Both tables live until the `AsLock` is dropped, and `readers`
        // is never mutated.
        unsafe { &*self.active_table.0.load(Ordering::Relaxed) }
            .readers
            .len()
    }

    /// Obtain a read guard to the active table. This never blocks on a writer.
    ///
    /// # Panics
    ///
    /// If one reader shard already counts `usize::MAX / 2` read guards. Only
    /// leaked guards (e.g. from `mem::forget`) can cause this, as with
    /// `RwLock`'s reader count overflow.
    pub fn read(&self) -> AsLockReadGuard<'_, T> {
        let thread_index = thread_index();
        loop {
            // Select a candidate table. This is part of the handshake.
            let table_ptr = self.active_table.0.load(Ordering::Relaxed);
            // SAFETY: Both tables live until the `AsLock` is dropped.
            let table = unsafe { &*table_ptr };
            let shard = thread_index & (table.readers.len() - 1);
            let counter = &table.readers[shard].0;

            // This is part of the handshake.
            let overflow = counter.fetch_add(1, Ordering::Relaxed) > MAX_READERS_PER_SHARD;
            // TODO: Once loom models SeqCst accesses
            // (https://github.com/tokio-rs/loom/issues/180), try to remove the
            // `fence` and update orderings.
            fence(Ordering::SeqCst);
            if !overflow && self.active_table.0.load(Ordering::Acquire) == table_ptr {
                #[cfg(debug_assertions)]
                track_read_guard(std::ptr::from_ref(counter) as usize, table_ptr as usize);
                return AsLockReadGuard {
                    // SAFETY: This table is active, and our increment keeps
                    // the writer from mutating it until the guard is dropped.
                    data: unsafe { table.data.read() },
                    counter,
                    _not_send: PhantomData,
                };
            }

            // A writer swapped the tables, so we will need to try again. This
            // is part of the handshake.
            counter.fetch_sub(1, Ordering::Relaxed);
            // After the decrement, so that the lock stays usable if the panic
            // is caught.
            assert!(!overflow, "AsLock reader count overflow");
            #[cfg(any(loom, miri))]
            coverage::hit(coverage::Event::ReadRetried);
            spin_loop();
        }
    }

    /// Create an `AsLockWriteGuard` to allow users to update the data. There will
    /// only be 1 `AsLockWriteGuard` at a time.
    ///
    /// This function may be slow because:
    /// 1. Another write guard exists.
    /// 2. A read guard still points to the standby table, meaning that said read guard came into
    ///    existence before the last write guard was dropped.
    /// 3. Replaying all of the updates that were applied to the last write guard.
    ///
    /// # Deadlocks
    ///
    /// If the calling thread holds a read guard taken before the last write
    /// guard was dropped, since this waits for those to drop. Debug builds
    /// panic instead.
    ///
    /// # Panics
    ///
    /// If the calling thread holds this lock's write guard.
    ///
    /// If the lock is poisoned: an earlier update panicked partway through
    /// updating a table, so the two tables may differ. Readers are unaffected:
    /// they keep seeing the table from before that update. A panic while
    /// holding a write guard, but outside an update, doesn't poison the lock.
    ///
    /// Replaying the last write guard's updates can also panic, if one of them
    /// panics on its second application. That poisons the lock too.
    pub fn write(&self) -> AsLockWriteGuard<'_, T> {
        self.write_unless_poisoned().expect(POISONED)
    }

    /// Calls `f` with the active table, then the standby table once the
    /// pending updates are replayed on it, so that a test can check that its
    /// updates keep the two identical (see [`UpdateTables`]).
    ///
    /// Takes a write guard and then a read guard, so it blocks, deadlocks and
    /// panics as [`write`](Self::write) and [`read`](Self::read) do.
    pub fn compare_tables<R>(&self, f: impl FnOnce(&T, &T) -> R) -> R {
        let standby = self.write();
        let active = self.read();
        f(&active, &standby)
    }

    /// `write`, but returns `None` if the lock is poisoned instead of
    /// panicking.
    fn write_unless_poisoned(&self) -> Option<AsLockWriteGuard<'_, T>> {
        // Done first to ensure that writes are single threaded.
        let mut writer = self
            .writer
            .lock_unless(|| self.writer_waits_on_this_thread());
        if writer.poisoned {
            return None;
        }

        // SAFETY: The tables live until the `AsLock` is dropped.
        let standby = unsafe { &*writer.standby };
        #[cfg(debug_assertions)]
        assert!(
            !holds_read_guard(|_, table| table == std::ptr::from_ref(standby) as usize),
            "{STALE_READ_GUARD}"
        );
        #[cfg(debug_assertions)]
        self.waiting_on.store(
            std::ptr::from_ref(standby) as usize,
            std::sync::atomic::Ordering::SeqCst,
        );

        // Wait for read guards from before the last swap. This is part of the
        // handshake.
        fence(Ordering::SeqCst);
        for shard in &*standby.readers {
            // Fresh for each shard: one long-held guard shouldn't make the
            // writer sleep through the others clearing.
            let mut backoff = Backoff::new();
            while shard.0.load(Ordering::Acquire) != 0 {
                #[cfg(any(loom, miri))]
                coverage::hit(coverage::Event::WriteWaitedOnShard);
                backoff.snooze();
            }
        }
        #[cfg(debug_assertions)]
        self.waiting_on
            .store(0, std::sync::atomic::Ordering::SeqCst);

        // SAFETY: All readers have left the standby table, none will use it
        // until the next swap, and `writer` guarantees this is the only writer.
        let mut data = unsafe { standby.data.write() };

        // Replay all ops on the standby table. Poisoned until the replay
        // finishes (see `Writer::poisoned`).
        writer.poisoned = true;
        for op in writer.ops_to_replay.drain(..) {
            op(&mut data);
        }
        writer.poisoned = false;

        Some(AsLockWriteGuard {
            data,
            active_table: &self.active_table.0,
            writer,
        })
    }
}

impl<T> Drop for AsLock<T> {
    fn drop(&mut self) {
        let active = self.active_table.0.load(Ordering::Relaxed);
        let standby = self.writer.get_mut().standby;
        // SAFETY: Both came from `Box::into_raw` and are only ever swapped, so
        // they are valid and distinct, and with `&mut self` nothing else
        // references them. Both are boxed before either is dropped, so a
        // panicking `T::drop` still frees the other.
        let _tables = unsafe { (Box::from_raw(active), Box::from_raw(standby)) };
    }
}

impl<T> AsLock<T>
where
    T: Clone,
{
    /// Create an `AsLock` with one reader shard per core.
    pub fn new(t: T) -> AsLock<T> {
        Self::from_identical(t.clone(), t)
    }

    /// Like `new`, but with `num_shards` reader shards per table. See
    /// `from_identical_with_shards`.
    pub fn with_shards(t: T, num_shards: usize) -> AsLock<T> {
        Self::from_identical_with_shards(t.clone(), t, num_shards)
    }
}

impl<T> Default for AsLock<T>
where
    T: Default + Clone,
{
    /// Clones one `T::default()` rather than calling it twice, because two
    /// defaults can differ (e.g. `HashMap`'s random hasher).
    fn default() -> AsLock<T> {
        Self::new(T::default())
    }
}

#[cfg_attr(
    debug_assertions,
    expect(
        clippy::missing_fields_in_debug,
        reason = "`waiting_on` is only for deadlock detection"
    )
)]
impl<T: fmt::Debug> fmt::Debug for AsLock<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let num_ops_to_replay = self
            .writer
            .lock_unless(|| self.writer_waits_on_this_thread())
            .ops_to_replay
            .len();
        let mut d = f.debug_struct("AsLock");
        d.field("num_ops_to_replay", &num_ops_to_replay);
        // A poisoned lock's standby table may be half-updated, and `write`
        // would panic, so it isn't shown.
        let standby = self.write_unless_poisoned();
        match &standby {
            Some(wg) => d.field("standby_table", &**wg),
            None => d.field("poisoned", &true),
        };
        d.field("active_table", &*self.read()).finish()
    }
}

impl<T> Drop for AsLockReadGuard<'_, T> {
    /// Notify the writer that this reader is done with the table.
    fn drop(&mut self) {
        // The writer may mutate the data as soon as the counter is released.
        self.data.end();
        self.counter.fetch_sub(1, Ordering::Release);
        #[cfg(debug_assertions)]
        untrack_read_guard(std::ptr::from_ref(self.counter) as usize);
    }
}

impl<T> std::ops::Deref for AsLockReadGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        &self.data
    }
}

impl<T: fmt::Debug> fmt::Debug for AsLockReadGuard<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

impl<T> AsLockWriteGuard<'_, T> {
    /// Takes an update which will change the state of the underlying data.
    ///
    /// Users should never use the return value to directly mutate the tables,
    /// since this will lead to them going out of sync.
    ///
    /// The update must be `'static` because it is replayed after this guard is
    /// dropped.
    ///
    /// If `apply_first` panics, none of this guard's updates are published,
    /// and the lock is poisoned (see `AsLock::write`).
    ///
    /// # Panics
    ///
    /// If an earlier update through this guard panicked partway, and the panic
    /// was caught: the table is already half-updated, so the lock is poisoned.
    pub fn update_tables<'a, R>(
        &'a mut self,
        mut update: impl UpdateTables<'a, T, R> + 'static + Sized + Send,
    ) -> R {
        // Poisoned until the update returns (see `Writer::poisoned`).
        assert!(!self.writer.poisoned, "{POISONED}");
        self.writer.poisoned = true;
        let res = update.apply_first(&mut self.data);
        self.writer.poisoned = false;

        self.writer.ops_to_replay.push(Box::new(move |table| {
            update.apply_second(table);
        }));

        res
    }

    /// Like `update_tables` but allows the user to pass a closure for
    /// convenience. Only allows return values that own their data, since a
    /// borrowed one could be a `&mut` into one table, letting the tables
    /// diverge (see `UpdateTables`).
    ///
    /// If `update` panics, none of this guard's updates are published, and
    /// the lock is poisoned (see `AsLock::write`).
    ///
    /// # Panics
    ///
    /// If an earlier update through this guard panicked partway, and the panic
    /// was caught: the table is already half-updated, so the lock is poisoned.
    pub fn update_tables_closure<R>(
        &mut self,
        update: impl Fn(&mut T) -> R + 'static + Sized + Send,
    ) -> R {
        WriteGuard::update_tables_closure(self, update)
    }

    /// Like `update_tables_closure`, but `update` also takes `args` by value:
    /// cloned for the first table and moved into the second, so that `update`
    /// can consume them (e.g. `Vec::push`) with one clone rather than two.
    ///
    /// If `update` panics, none of this guard's updates are published, and
    /// the lock is poisoned (see `AsLock::write`).
    ///
    /// # Panics
    ///
    /// If an earlier update through this guard panicked partway, and the panic
    /// was caught: the table is already half-updated, so the lock is poisoned.
    pub fn update_tables_with<A, R>(
        &mut self,
        args: A,
        update: impl Fn(&mut T, A) -> R + 'static + Send,
    ) -> R
    where
        A: 'static + Clone + Send,
    {
        WriteGuard::update_tables_with(self, args, update)
    }
}

impl<T> sealed::Sealed for AsLockWriteGuard<'_, T> {}

impl<T> WriteGuard for AsLockWriteGuard<'_, T> {
    type Table = T;

    fn update_tables<'a, R>(
        &'a mut self,
        update: impl UpdateTables<'a, T, R> + 'static + Send,
    ) -> R {
        AsLockWriteGuard::update_tables(self, update)
    }
}

impl<T> Drop for AsLockWriteGuard<'_, T> {
    fn drop(&mut self) {
        // Readers may use the data as soon as the tables are swapped.
        self.data.end();

        // Don't publish a half-updated table (see `Writer::poisoned`).
        if self.writer.poisoned {
            return;
        }

        let active = self.active_table.load(Ordering::Relaxed);
        // This is part of the handshake.
        self.active_table
            .store(self.writer.standby, Ordering::Release);
        self.writer.standby = active;
    }
}

impl<T> std::ops::Deref for AsLockWriteGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        &self.data
    }
}

impl<T: fmt::Debug> fmt::Debug for AsLockWriteGuard<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AsLockWriteGuard")
            .field("num_ops_to_replay", &self.writer.ops_to_replay.len())
            .field("standby_table", &**self)
            .finish()
    }
}

#[cfg(test)]
#[path = "sync_test.rs"]
mod test;
