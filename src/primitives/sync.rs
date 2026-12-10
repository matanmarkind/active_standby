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
    /// The table write guards update; `AsLock::active_table` points readers at
    /// the other one. Freed, with the active table, when the `AsLock` is
    /// dropped.
    standby: *mut Table<T>,

    /// When `update_tables` is called, the standby table is updated
    /// immediately. We then store the update here, to be replayed on the
    /// other table.
    ops_to_replay: OpsToReplay<T>,

    /// Set while an update is being applied to a table, and cleared once it
    /// returns. It only stays set if the update panicked partway through,
    /// which may leave that table half-updated, so that the two tables differ.
    /// The write guard then doesn't swap the tables, so readers keep the
    /// active table, which the update never touched, and every later `write`
    /// panics.
    ///
    /// A panic while a write guard is held, but outside an update, leaves both
    /// tables whole, so it doesn't poison the lock.
    poisoned: bool,
}

// SAFETY: The raw `standby` pointer is the only reason `Writer` isn't
// automatically `Send`. It owns that table like the `Box<Table<T>>` it came
// from, so it is `Send` under the same condition.
unsafe impl<T> Send for Writer<T> where Table<T>: Send {}

/// Number of reader shards used when `available_parallelism` can't tell how
/// many cores there are.
const FALLBACK_NUM_SHARDS: usize = 8;

/// Upper bound on the number of reader shards per table, to bound the memory
/// used by a single lock. More shards than thread indices could never be
/// used. Must be a power of two.
const MAX_NUM_SHARDS: usize = NUM_THREAD_INDICES;
const _: () = assert!(MAX_NUM_SHARDS.is_power_of_two());

/// Most read guards a single shard counts before `read` panics. If a count
/// wrapped to 0, the writer would mutate a table under live read guards. Only
/// leaked guards (`mem::forget`) can get near this: on 32-bit targets, leaking
/// 2^32 of them takes about a minute. The half of the range above the limit
/// absorbs increments from other threads racing to the same check, so the
/// count can never wrap.
const MAX_READERS_PER_SHARD: usize = usize::MAX / 2;

/// Pads and aligns a value to the size of a cache line, so that two values
/// never share one. Without this, reader counters for different shards would
/// sit next to each other in memory, and threads updating "their own" counter
/// would still contend on the shared cache line (false sharing).
///
/// 128 bytes on `x86_64` (the spatial prefetcher pulls in pairs of 64 byte
/// lines), aarch64 (Apple silicon has 128 byte lines) and powerpc64; 64 bytes
/// elsewhere. These match `crossbeam_utils::CachePadded`.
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
    /// Number of readers that have announced they are using this table, split
    /// over shards so concurrent readers on different threads don't contend on
    /// one cache line. A reader increments the shard for its thread, and its
    /// `AsLockReadGuard` decrements that same shard on drop. The writer waits
    /// until every shard of the standby table is 0 before mutating `data`.
    readers: Box<[CachePadded<AtomicUsize>]>,
    /// Tracked so that loom can check that readers and the writer never use
    /// it at once (see `TrackedCell`).
    data: TrackedCell<T>,
}

impl<T> Table<T> {
    /// `num_shards` must already be normalized (see `normalize_num_shards`).
    fn new(data: T, num_shards: usize) -> Table<T> {
        // `read` picks a shard with `thread_index & (num_shards - 1)`, which
        // needs at least 1 shard, and only reaches every shard if the count is a
        // power of two. Cheap, since this only runs on construction.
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
/// (shards), picked per thread, instead of on a single shared lock word. This
/// lets reads scale with the number of cores. By default there is one shard per
/// core (see `with_shards` to choose); threads that share a shard still work
/// correctly, they just contend with each other.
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
    // The table readers use. Only write guards store it, swapping in the
    // standby table when dropped, so reads never block on the writer.
    //
    // Loaded by every read, so it gets a cache line to itself. Otherwise the
    // writer's updates to the fields next to it (e.g. locking `writer` on
    // every write) would invalidate the line under readers.
    active_table: CachePadded<AtomicPtr<Table<T>>>,

    /// Holds the log of operations to be performed on the second table. This
    /// gets played on the standby table when creating an `AsLockWriteGuard`,
    /// as opposed to when dropping it, to minimize lock contention. This is in
    /// the hopes that by waiting until the next time a `AsLockWriteGuard` is
    /// created, we give the readers time to switch to reading from the new
    /// `active_table`.
    ///
    /// This mutex is used to guarantee that `write` is single threaded, and so
    /// locking it must be done before any operation other that `read`.
    writer: Mutex<Writer<T>>,

    // The table the writer is waiting for readers to leave, or 0, for
    // `writer_waits_on_this_thread`. A std atomic, outside loom's models, so
    // always SeqCst.
    #[cfg(debug_assertions)]
    waiting_on: std::sync::atomic::AtomicUsize,

    // Make `Send`/`Sync` only when `RwLock<T>` would be: `Send` needs
    // `T: Send`, `Sync` needs `T: Send + Sync`. Without this, `AsLock` would be
    // `Sync` whenever `T: Send`: the `AtomicPtr` field is `Sync` for any `T`,
    // and the mutex only needs `T: Send`. This also tells the drop checker
    // that `AsLock` owns `T`.
    _send_sync_like_rwlock: PhantomData<std::sync::RwLock<T>>,
}

/// Guard used for reading the active table. Holding one across an `.await`
/// (or for a long time in general) blocks the writer from taking the next
/// write guard.
pub struct AsLockReadGuard<'r, T> {
    data: TrackedRef<'r, T>,
    // The shard incremented in `read`, decremented on drop.
    counter: &'r AtomicUsize,

    // `!Send`, like std's read guards. A guard belongs with the thread that
    // took it: the main use of sending one, holding it across an `.await`,
    // only stalls the writer. And since a thread's guards stay on it, a thread
    // waiting on its own guard can be detected rather than deadlocking. Still
    // `Sync` when `T: Sync`, so scoped threads can share `&guard`.
    _not_send: PhantomData<std::sync::MutexGuard<'static, ()>>,
}

/// Guard used for updating the tables.
pub struct AsLockWriteGuard<'w, T> {
    // Swapped with `Writer::standby` on drop.
    active_table: &'w AtomicPtr<Table<T>>,

    // The standby table's data. `write` waited for all readers to leave the
    // standby table, and no new reader can start using it until the swap in
    // `drop`, so this is the only reference to it.
    data: TrackedMut<'w, T>,

    // Hold onto updates for replay when the next AsLockWriteGuard is created. This
    // Mutex also prevents any other thread from utilizing the `AsLock`, other
    // than calls to `read`.
    writer: MutexGuard<'w, Writer<T>>,
}

/// Default number of shards: the number of cores, or `FALLBACK_NUM_SHARDS` if
/// that is unknown. Cached since `available_parallelism` can be slow (on Linux
/// it reads cgroup files) and locks may be created often.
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
        // SAFETY: Tables are valid for the life of `AsLock` (see `read`). Only
        // the `readers` slice is accessed, which is never mutated.
        //
        // Relaxed: both tables have the same `readers` length, set at
        // construction, so either pointer gives the right answer.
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
            // Relaxed: this only picks a candidate table. Nothing is trusted
            // until the reload below confirms it, so this load isn't part of
            // the handshake described there, and the data is only read after
            // that reload's Acquire. All we touch before then is `readers`,
            // which is never mutated after construction. A stale pointer just
            // fails the reload and retries.
            let table_ptr = self.active_table.0.load(Ordering::Relaxed);
            // SAFETY: The safety issue here is active_table being an invalid
            // ptr. This should never happen since standby/active table are
            // created on creation and only dropped when AsLock is dropped. In
            // between they are swapped, but that shouldn't affect their
            // valididty as pointers.
            let table = unsafe { &*table_ptr };
            // Both tables have the same number of shards, always a power of
            // two, so the shard can be picked with a mask.
            let shard = thread_index & (table.readers.len() - 1);
            let counter = &table.readers[shard].0;

            // Announce this reader on the table, then check that the table is
            // still the active one. Loading the pointer and incrementing the
            // counter are not atomic: between them a writer may swap the
            // tables and start mutating the table we loaded (now the standby
            // table), having already seen our counter at 0.
            //
            // So this is one half of a handshake with the writer, the same as
            // unsync's (see `unsync::Reader::read`). Each side stores one
            // location and then loads the other's: we increment our counter
            // then reload `active_table`; the writer swaps `active_table` (when
            // the last write guard is dropped) then loads the counters (in the
            // next `write`). A SeqCst fence between the store and the load, on
            // both sides, guarantees at least one side sees the other's store:
            // either the writer sees our increment and waits for this guard,
            // or our reload sees the swap and we back out without touching the
            // data. Acquire/Release alone can't: both loads could miss, and the
            // writer would mutate the table under us.
            //
            // SeqCst on all four accesses instead of the fences would also
            // work, and saves an `mfence` per read on x86. But loom models
            // SeqCst accesses only as AcqRel, while it does model SeqCst
            // fences, so with fences the loom models check the ordering this
            // code actually relies on, rather than a loom-only stand-in.
            //
            // TODO: Once loom models SeqCst accesses
            // (https://github.com/tokio-rs/loom/issues/180), switch both
            // halves of this handshake, and unsync's, to SeqCst accesses and
            // drop the fences. Measure `rguard_solo/sync` before and
            // after: the fence cost about 3 ns per read here (11 -> 14 ns),
            // within this machine's noise for contended reads.
            //
            // The fence orders the increment, so it can be Relaxed. The reload
            // is Acquire, pairing with the writer's Release swap so that we
            // see the updates it published to this table.
            let overflow = counter.fetch_add(1, Ordering::Relaxed) > MAX_READERS_PER_SHARD;
            fence(Ordering::SeqCst);
            if !overflow && self.active_table.0.load(Ordering::Acquire) == table_ptr {
                #[cfg(debug_assertions)]
                track_read_guard(std::ptr::from_ref(counter) as usize, table_ptr as usize);
                return AsLockReadGuard {
                    // SAFETY: The writer only mutates the standby table, after
                    // waiting for its counters to reach 0. This table is
                    // active, and our increment keeps the writer from mutating
                    // it until the guard (which decrements it) is dropped.
                    data: unsafe { table.data.read() },
                    counter,
                    _not_send: PhantomData,
                };
            }

            // Each retry requires a writer to have swapped the tables since the
            // last load, so readers make progress unless writers continuously
            // complete writes in that tiny window (lock-free, not wait-free).
            //
            // Relaxed: we never touched the data, so this decrement has nothing
            // to order before the writer's mutation. Being an RMW, it also
            // doesn't break the Release of other readers' decrements on this
            // counter: a writer whose load sees our decrement still
            // synchronizes with theirs.
            counter.fetch_sub(1, Ordering::Relaxed);
            // After the decrement, so that the lock stays usable if the panic
            // is caught.
            assert!(!overflow, "AsLock reader count overflow");
            #[cfg(any(loom, miri))]
            coverage::hit(coverage::Event::ReadRetried);
            spin_loop();
        }
    }

    /// Create an `AsLockWriteGuard` to allow users to update the the data. There will
    /// only be 1 `AsLockWriteGuard` at a time.
    ///
    /// This function may be slow because:
    /// 1. Another write guard exists.
    /// 2. A read guard still points to the standby table, meaning that said read guard came into
    ///    existence before the last write guard was dropped. The writer spins briefly waiting for
    ///    it, then yields and sleeps (up to 1 ms at a time) instead of burning a core.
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

        // Wait for `AsLockReadGuard`s which exist from before the last swap.
        // Each shard only needs to be seen at 0 once: any reader incrementing
        // it after that will see the swap when it reloads `active_table` and
        // back out without touching the data (see `read`).
        //
        // The fence is the writer's half of the handshake described there.
        // The swap it orders before the loads below was made when the last
        // write guard was dropped, possibly on another thread; the `writer`
        // lock orders that swap before this fence, which is all the fence's
        // guarantee needs.
        //
        // The loads are Acquire, pairing with the Release decrement in
        // `AsLockReadGuard::drop`: a load that sees a reader's decrement also
        // sees everything that reader did before it, so its reads of the data
        // happen before our writes below.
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

        // SAFETY: All readers have left the standby table, and none will use
        // it until the next swap (see above). `writer` guarantees this is the
        // only writer, so this is the only reference to the data.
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
        // Relaxed: `&mut self` means no other thread can be using the lock,
        // and whatever handed us `self` already synchronized with the last
        // thread that did.
        let active = self.active_table.0.load(Ordering::Relaxed);
        let standby = self.writer.get_mut().standby;
        // SAFETY: Both came from `Box::into_raw` in `from_identical_with_shards`
        // and are only ever swapped, so they are valid and distinct, and with
        // `&mut self` nothing else references them. Both are boxed before
        // either is dropped, so a panicking `T::drop` still frees the other.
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
    /// defaults can differ: each `HashMap::default()` gets its own random
    /// hasher, so the two tables would iterate in different orders.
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
    /// Notify the writer that this reader is done with the table. Release so
    /// that our reads of the data happen before the writer's next mutation:
    /// the writer's Acquire load that sees the counter drop also sees our
    /// reads as done. Relaxed would let those reads be reordered past the
    /// decrement, i.e. still be in progress while the writer mutates the data.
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
    /// Takes an update which will change the state of the underlying data. This
    /// is done through the interface of `UpdateTables`.
    ///
    /// Users should never use the return value to directly mutate the tables,
    /// since this will lead to them going out of sync.
    ///
    /// The update passed in must be valid for 'static because it will outlive
    /// the `AsLockWriteGuard` taking the update, so we can't make any limitations on
    /// it.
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
        // Poisoned until the update returns (see `Writer::poisoned`). Once
        // poisoned it stays so, even if the caller caught the panic and kept
        // using this guard, or the guard would publish a half-updated table.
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
    /// convenience. Only allows return values that own their data.
    ///
    /// This is deliberate. A return value borrowing the table with the
    /// guard's lifetime (as `UpdateTables<'a, ..>` allows) can be a `&mut`
    /// into one table, and writing through it changes only that table, so the
    /// tables diverge (see the `UpdateTables` docs). The closure API stays
    /// owned-only rather than widen that opening for a convenience.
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

        // An update panicked partway, so the standby table may be
        // half-updated. Don't publish it: readers keep the active table, which
        // this guard never touched (see `Writer::poisoned`).
        if self.writer.poisoned {
            return;
        }

        // Relaxed: only write guards store `active_table`, under `writer`,
        // which orders earlier guards' stores before this load.
        let active = self.active_table.load(Ordering::Relaxed);

        // Swap the tables. This store is the writer's in the handshake
        // described in `read`; the fence in the next `write` orders it before
        // that write's counter loads. It is Release so that a reader whose
        // Acquire reload sees the new pointer also sees our writes to `data`.
        self.active_table
            .store(self.writer.standby, Ordering::Release);
        self.writer.standby = active;

        // Only after swapping the tables should we drop the Mutex to
        // `writer`, allowing a new AsLockWriteGuard.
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
