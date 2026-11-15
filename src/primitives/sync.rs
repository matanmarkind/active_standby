use crate::types::*;
use std::fmt;
use std::marker::PhantomData;
use std::num::NonZeroUsize;
use std::sync::OnceLock;

// When `update_tables` is called, the `standby_table` is updated immediately.
// We then store the update ops to be replayed on the other table.
type OpsToReplay<T> = Mutex<Vec<Box<dyn FnOnce(&mut T) + Send>>>;
type OpsToReplayGuard<'w, T> = MutexGuard<'w, Vec<Box<dyn FnOnce(&mut T) + Send>>>;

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
/// lockless version which requires independent copies per thread/task).
///
/// Readers announce themselves on one of several cache padded counters
/// (shards), picked per thread, instead of on a single shared lock word. This
/// lets reads scale with the number of cores. By default there is one shard per
/// core (see `with_shards` to choose); threads that share a shard still work
/// correctly, they just contend with each other.
pub struct AsLock<T> {
    // The underlying tables. These tables will be utilized directly both for
    // writing and reading. Each table's reader counters guarantee that this is
    // safe; in practice blocking writes when there are pre-existing read
    // guards. The use of AtomicPtr allows this struct to be `Sync`, so that
    // when a `AsLockWriteGuard` is dropped, the tables can be swapped without
    // ever blocking reads.
    //
    // `active_table` is loaded by every read, so it gets a cache line to itself.
    // Otherwise the writer's updates to the fields next to it (e.g. locking
    // `ops_to_replay` on every write) would invalidate the line under readers.
    active_table: CachePadded<AtomicPtr<Table<T>>>,
    standby_table: AtomicPtr<Table<T>>,

    /// Log of operations to be performed on the second table. This gets played
    /// on the standby table when creating an `AsLockWriteGuard`, as opposed to when
    /// dropping it, to minimize lock contention. This is in the hopes that by
    /// waiting until the next time a `AsLockWriteGuard` is created, we give the
    /// readers time to switch to reading from the new `active_table`.
    ///
    /// This mutex is used to guarantee that `write` is single threaded, and so
    /// locking it must be done before any operation other that `read`.
    ops_to_replay: OpsToReplay<T>,

    // Make `Send`/`Sync` only when `RwLock<T>` would be: `Send` needs
    // `T: Send`, `Sync` needs `T: Send + Sync`. Without this, the `AtomicPtr`
    // fields, which are `Send + Sync` for any `T`, make `AsLock` `Send + Sync`
    // unconditionally. This also tells the drop checker that `AsLock` owns `T`.
    _send_sync_like_rwlock: PhantomData<std::sync::RwLock<T>>,
}

/// Guard used for reading the active table. Like the lockless read guard, this
/// is `Send` and `Sync` when `T: Sync`, so it may be dropped on a different
/// thread than the one that created it. Note that holding a read guard across
/// an `.await` (or for a long time in general) blocks the writer from taking
/// the next write guard.
pub struct AsLockReadGuard<'r, T> {
    data: TrackedRef<'r, T>,
    // The exact shard incremented in `read`, so the decrement is correct no
    // matter which thread drops the guard.
    counter: &'r AtomicUsize,
}

/// Guard used for updating the tables.
pub struct AsLockWriteGuard<'w, T> {
    // Pointers to the tables. Used to swap them on drop.
    active_table: &'w AtomicPtr<Table<T>>,
    standby_table: &'w AtomicPtr<Table<T>>,

    // The standby table's data. `write` waited for all readers to leave the
    // standby table, and no new reader can start using it until the swap in
    // `drop`, so this is the only reference to it.
    data: TrackedMut<'w, T>,

    // Hold onto updates for replay when the next AsLockWriteGuard is created. This
    // Mutex also prevents any other thread from utilizing the `AsLock`, other
    // than calls to `read`.
    ops_to_replay: OpsToReplayGuard<'w, T>,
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

/// Undo the increment that took `counter` past `MAX_READERS_PER_SHARD`, then
/// panic. Undoing it first leaves the lock usable if the panic is caught.
/// Kept out of line so that `read`'s fast path is only a compare and branch.
#[cold]
#[inline(never)]
fn reader_count_overflow(counter: &AtomicUsize) -> ! {
    // Relaxed, as for the back-out in `read`: this reader never touched the
    // data.
    counter.fetch_sub(1, Ordering::Relaxed);
    panic!("AsLock reader count overflow");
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
            standby_table: AtomicPtr::new(Box::into_raw(Box::new(Table::new(t2, num_shards)))),
            ops_to_replay: Mutex::default(),
            _send_sync_like_rwlock: PhantomData,
        }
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
            // lockless's (see `lockless::Reader::read`). Each side stores one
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
            // halves of this handshake, and lockless's, to SeqCst accesses and
            // drop the fences. Measure `rguard_uncontended/sync` before and
            // after: the fence cost about 3 ns per read here (11 -> 14 ns),
            // within this machine's noise for contended reads.
            //
            // The fence orders the increment, so it can be Relaxed. The reload
            // is Acquire, pairing with the writer's Release swap so that we
            // see the updates it published to this table.
            if counter.fetch_add(1, Ordering::Relaxed) > MAX_READERS_PER_SHARD {
                reader_count_overflow(counter);
            }
            fence(Ordering::SeqCst);
            if self.active_table.0.load(Ordering::Acquire) == table_ptr {
                return AsLockReadGuard {
                    // SAFETY: The writer only mutates the standby table, after
                    // waiting for its counters to reach 0. This table is
                    // active, and our increment keeps the writer from mutating
                    // it until the guard (which decrements it) is dropped.
                    data: unsafe { table.data.read() },
                    counter,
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
    pub fn write(&self) -> AsLockWriteGuard<'_, T> {
        // Done first to ensure that writes are single threaded.
        let mut ops_to_replay = self.ops_to_replay.lock();

        // SAFETY: The safety issue here is standby_table being an invalid ptr.
        // This should never happen since standby/active table are created on
        // creation and only dropped when `AsLock` is dropped. In between they
        // are swapped, but that shouldn't affect their valididty as pointers.
        //
        // Relaxed: only writers store `standby_table`, and they do so while
        // holding `ops_to_replay`, whose lock we now hold, so the lock already
        // orders this load, and the last writer's updates to the table, after
        // the last swap.
        let standby = unsafe { &*self.standby_table.load(Ordering::Relaxed) };

        // Wait for `AsLockReadGuard`s which exist from before the last swap.
        // Each shard only needs to be seen at 0 once: any reader incrementing
        // it after that will see the swap when it reloads `active_table` and
        // back out without touching the data (see `read`).
        //
        // The fence is the writer's half of the handshake described there.
        // The swap it orders before the loads below was made when the last
        // write guard was dropped, possibly on another thread; the
        // `ops_to_replay` lock orders that swap before this fence, which is
        // all the fence's guarantee needs.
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
                backoff.snooze();
            }
        }

        // SAFETY: All readers have left the standby table, and none will use
        // it until the next swap (see above). `ops_to_replay` guarantees this
        // is the only writer, so this is the only reference to the data.
        let mut data = unsafe { standby.data.write() };

        // Replay all ops on the standby table.
        for op in ops_to_replay.drain(..) {
            op(&mut data);
        }

        AsLockWriteGuard {
            data,
            active_table: &self.active_table.0,
            standby_table: &self.standby_table,
            ops_to_replay,
        }
    }
}

impl<T> Drop for AsLock<T> {
    fn drop(&mut self) {
        // Relaxed: `&mut self` means no other thread can be using the lock,
        // and whatever handed us `self` already synchronized with the last
        // thread that did.
        //
        // SAFETY: Tables are created on class creation, and while swapped, they
        // are never changed to an invalid state during the life of `AsLock`.
        unsafe {
            let _active_table = Box::from_raw(self.active_table.0.load(Ordering::Relaxed));
            let _standby_table = Box::from_raw(self.standby_table.load(Ordering::Relaxed));
        }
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
    T: Default,
{
    fn default() -> AsLock<T> {
        Self::from_identical(T::default(), T::default())
    }
}

impl<T: fmt::Debug> fmt::Debug for AsLock<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let num_ops_to_replay = self.ops_to_replay.lock().len();
        f.debug_struct("AsLock")
            .field("num_ops_to_replay", &num_ops_to_replay)
            .field("standby_table", &*self.write())
            .field("active_table", &*self.read())
            .finish()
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
    pub fn update_tables<'a, R>(
        &'a mut self,
        mut update: impl UpdateTables<'a, T, R> + 'static + Sized + Send,
    ) -> R {
        let res = update.apply_first(&mut self.data);

        self.ops_to_replay.push(Box::new(move |table| {
            update.apply_second(table);
        }));

        res
    }

    /// Like `update_tables` but allows the user to pass a closure for
    /// convenience. Only allows return values that own their data.
    ///
    /// TODO: Consider allowing return values that have lifetimes, this should
    /// likely be as safe as the explicit `UpdateTables` trait.
    pub fn update_tables_closure<R>(
        &mut self,
        update: impl Fn(&mut T) -> R + 'static + Sized + Send,
    ) -> R {
        let res = update(&mut self.data);

        self.ops_to_replay.push(Box::new(move |table| {
            update(table);
        }));

        res
    }
}

impl<T> Drop for AsLockWriteGuard<'_, T> {
    fn drop(&mut self) {
        // Readers may use the data as soon as the tables are swapped.
        self.data.end();

        // Relaxed: only writers store either pointer, and we hold
        // `ops_to_replay`, so these loads only need to see earlier writers'
        // stores, which the lock already orders before us.
        let active_table = self.active_table.load(Ordering::Relaxed);
        let standby_table = self.standby_table.load(Ordering::Relaxed);
        assert_ne!(active_table, standby_table);

        // Swap the active and standby tables. These should never fail because
        // there can only ever be 1 writer which spawns only 1 AsLockWriteGuard,
        // so the failure orderings are Relaxed.
        //
        // The `active_table` swap is the writer's store in the handshake
        // described in `read`; the fence in the next `write` orders it before
        // that write's counter loads. It is Release so that a reader whose
        // Acquire reload sees the new pointer also sees our writes to `data`.
        let res = self.active_table.compare_exchange(
            active_table,
            standby_table,
            Ordering::Release,
            Ordering::Relaxed,
        );
        assert_eq!(res, Ok(active_table));

        // Relaxed: `standby_table` is only read by writers, under the lock,
        // whose release when this guard is dropped publishes this store.
        let res = self.standby_table.compare_exchange(
            standby_table,
            active_table,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
        assert_eq!(res, Ok(standby_table));

        // Only after swapping the tables should we drop the Mutex to
        // `ops_to_replay`, allowing a new AsLockWriteGuard.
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
            .field("num_ops_to_replay", &self.ops_to_replay.len())
            .field("standby_table", &**self)
            .finish()
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use std::thread;

    struct PushVec<T> {
        value: T,
    }
    impl<'a, T> UpdateTables<'a, Vec<T>, ()> for PushVec<T>
    where
        T: Clone,
    {
        fn apply_first(&mut self, table: &'a mut Vec<T>) {
            table.push(self.value.clone());
        }
        fn apply_second(self, table: &mut Vec<T>) {
            table.push(self.value); // Move the value instead of cloning.
        }
    }

    struct PopVec {}
    impl PopVec {
        fn apply<T>(table: &mut Vec<T>) -> Option<T> {
            table.pop()
        }
    }
    impl<'a, T> UpdateTables<'a, Vec<T>, Option<T>> for PopVec {
        fn apply_first(&mut self, table: &'a mut Vec<T>) -> Option<T> {
            Self::apply(table)
        }
        fn apply_second(self, table: &mut Vec<T>) {
            Self::apply(table);
        }
    }

    #[test]
    fn one_write_guard() {
        // TODO: Have a multithreaded test for this.
        let writer = AsLock::<Vec<i32>>::default();
        let _wg = writer.write();
        // let wg2 = writer.write();
    }

    #[test]
    fn publish_update() {
        let aslock = Arc::new(AsLock::<Vec<i32>>::default());
        assert_eq!(aslock.read().len(), 0);

        {
            let mut wg = aslock.write();
            wg.update_tables(PushVec { value: 2 });
            assert_eq!(wg.len(), 1);
            {
                // Perform check in another thread to avoid potential deadlock
                // (calling both read and write on aslock at the same time).
                let aslock = Arc::clone(&aslock);
                assert!(thread::spawn(move || {
                    assert_eq!(aslock.read().len(), 0);
                })
                .join()
                .is_ok());
            }
        }

        // When the write guard is dropped it publishes the changes to the readers.
        assert_eq!(*aslock.read(), vec![2]);
    }

    #[test]
    fn update_tables_closure() {
        let aslock = Arc::new(AsLock::<Vec<i32>>::default());
        assert_eq!(aslock.read().len(), 0);

        {
            let mut wg = aslock.write();
            wg.update_tables_closure(|vec| vec.push(2));
            assert_eq!(wg.len(), 1);
            {
                // Perform check in another thread to avoid potential deadlock
                // (calling both read and write on aslock at the same time).
                let aslock = Arc::clone(&aslock);
                assert!(thread::spawn(move || {
                    assert_eq!(aslock.read().len(), 0);
                })
                .join()
                .is_ok());
            }
        }

        // When the write guard is dropped it publishes the changes to the readers.
        assert_eq!(*aslock.read(), vec![2]);
    }

    #[test]
    fn multi_apply() {
        let aslock = AsLock::<Vec<i32>>::default();
        {
            let mut wg = aslock.write();
            wg.update_tables(PushVec { value: 2 });
            wg.update_tables(PushVec { value: 3 });
            wg.update_tables(PushVec { value: 4 });
            wg.update_tables(PopVec {});
            wg.update_tables(PushVec { value: 5 });
        }
        assert_eq!(*aslock.read(), vec![2, 3, 5]);
    }

    #[test]
    fn multi_publish() {
        let aslock = AsLock::<Vec<Box<i32>>>::default();
        {
            let mut wg = aslock.write();
            wg.update_tables(PushVec { value: Box::new(2) });
            wg.update_tables(PushVec { value: Box::new(3) });
            wg.update_tables(PopVec {});
            wg.update_tables(PushVec { value: Box::new(5) });
        }
        assert_eq!(*aslock.read(), vec![Box::new(2), Box::new(5)]);

        {
            let mut wg = aslock.write();
            wg.update_tables(PushVec { value: Box::new(9) });
            wg.update_tables(PushVec { value: Box::new(8) });
            wg.update_tables(PopVec {});
            wg.update_tables(PushVec { value: Box::new(7) });
        }
        assert_eq!(
            *aslock.read(),
            vec![Box::new(2), Box::new(5), Box::new(9), Box::new(7)]
        );

        {
            let mut wg = aslock.write();
            wg.update_tables(PopVec {});
        }
        assert_eq!(*aslock.read(), vec![Box::new(2), Box::new(5), Box::new(9)]);
    }

    #[test]
    fn multi_thread() {
        let aslock = Arc::new(AsLock::<Vec<i32>>::default());
        let aslock2 = Arc::clone(&aslock);
        let handler = thread::spawn(move || {
            while *aslock2.read() != vec![2, 3, 5] {
                // Since commits oly happen when an AsLockWriteGuard is dropped
                // no reader will see this state.
                assert_ne!(*aslock2.read(), vec![2, 3, 4]);
            }

            // Show multiple readers in multiple threads.
            let aslock3 = Arc::clone(&aslock2);
            let handler = thread::spawn(move || while *aslock3.read() != vec![2, 3, 5] {});
            assert!(handler.join().is_ok());
        });

        {
            let mut wg = aslock.write();
            wg.update_tables(PushVec { value: 2 });
            wg.update_tables(PushVec { value: 3 });
            wg.update_tables(PushVec { value: 4 });
            wg.update_tables(PopVec {});
            wg.update_tables(PushVec { value: 5 });
        }

        assert!(handler.join().is_ok());
    }

    #[test]
    fn debug_str() {
        let aslock = AsLock::<Vec<i32>>::default();
        assert_eq!(
            format!("{aslock:?}"),
            "AsLock { num_ops_to_replay: 0, standby_table: [], active_table: [] }"
        );
        {
            let mut wg = aslock.write();
            wg.update_tables(PushVec { value: 2 });
            assert_eq!(
                format!("{wg:?}"),
                "AsLockWriteGuard { num_ops_to_replay: 1, standby_table: [2] }"
            );
        }
        assert_eq!(
            format!("{aslock:?}"),
            "AsLock { num_ops_to_replay: 1, standby_table: [2], active_table: [2] }"
        );
        // The read guard is transparent in debug output, like a std/parking_lot
        // read guard: it shows only the underlying data.
        assert_eq!(format!("{:?}", aslock.read()), "[2]");
    }

    #[test]
    fn num_shards() {
        assert_eq!(normalize_num_shards(0), 1);
        assert_eq!(normalize_num_shards(1), 1);
        assert_eq!(normalize_num_shards(3), 4);
        assert_eq!(normalize_num_shards(16), 16);
        assert_eq!(normalize_num_shards(MAX_NUM_SHARDS + 1), MAX_NUM_SHARDS);
        assert_eq!(normalize_num_shards(usize::MAX), MAX_NUM_SHARDS);

        assert_eq!(AsLock::with_shards(0, 5).num_shards(), 8);
        let default_shards = AsLock::new(0).num_shards();
        assert!(default_shards.is_power_of_two());
        assert!(default_shards >= default_num_shards());
    }

    #[test]
    fn cache_padded() {
        // Each shard must sit on its own cache line.
        assert!(std::mem::align_of::<CachePadded<AtomicUsize>>() >= 64);
        assert_eq!(
            std::mem::size_of::<CachePadded<AtomicUsize>>(),
            std::mem::align_of::<CachePadded<AtomicUsize>>()
        );
    }

    #[test]
    fn access_tracking_is_free_outside_loom() {
        // Loom's access tracking must not cost the real guards anything.
        assert_eq!(
            std::mem::size_of::<TrackedCell<u64>>(),
            std::mem::size_of::<u64>()
        );
        assert_eq!(
            std::mem::size_of::<TrackedRef<'_, u64>>(),
            std::mem::size_of::<&u64>()
        );
        assert_eq!(
            std::mem::size_of::<TrackedMut<'_, u64>>(),
            std::mem::size_of::<&mut u64>()
        );
    }

    #[test]
    fn reader_count_overflow_panics() {
        let aslock = AsLock::<i32>::with_shards(1, 1);
        // Leaking enough guards to get here would take centuries on 64-bit, so
        // set the (only) shard's count directly.
        //
        // SAFETY: Tables are valid for the life of `aslock`, and only the reader
        // counters are accessed.
        let counter = &unsafe { &*aslock.active_table.0.load(Ordering::Relaxed) }.readers[0].0;

        // The last read that fits.
        counter.store(MAX_READERS_PER_SHARD, Ordering::Relaxed);
        drop(aslock.read());
        assert_eq!(counter.load(Ordering::Relaxed), MAX_READERS_PER_SHARD);

        // One more read panics instead of counting, and leaves the count as it
        // was.
        counter.store(MAX_READERS_PER_SHARD + 1, Ordering::Relaxed);
        let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(aslock.read())))
            .unwrap_err();
        assert_eq!(
            err.downcast_ref::<&str>(),
            Some(&"AsLock reader count overflow")
        );
        assert_eq!(counter.load(Ordering::Relaxed), MAX_READERS_PER_SHARD + 1);

        // Once those guards are gone, the lock works as usual: both writes
        // (which wait on each table in turn) go through.
        counter.store(0, Ordering::Relaxed);
        aslock.write().update_tables_closure(|t| *t += 1);
        aslock.write().update_tables_closure(|t| *t += 1);
        assert_eq!(*aslock.read(), 3);
    }

    // Every thread shares one shard: correct, just contended.
    #[test]
    fn single_shard_multi_thread() {
        let aslock = Arc::new(AsLock::<Vec<usize>>::with_shards(vec![], 1));
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let aslock = Arc::clone(&aslock);
                thread::spawn(move || {
                    // Updates only ever push increasing values, so any table a
                    // reader sees must be a prefix of 0, 1, 2, ...
                    loop {
                        let rg = aslock.read();
                        assert!(rg.iter().copied().eq(0..rg.len()));
                        if rg.len() == 100 {
                            break;
                        }
                    }
                })
            })
            .collect();

        for i in 0..100 {
            aslock.write().update_tables(PushVec { value: i });
        }
        for reader in readers {
            assert!(reader.join().is_ok());
        }
    }

    #[test]
    fn nested_reads() {
        let aslock = AsLock::<i32>::new(1);
        let rg1 = aslock.read();
        let rg2 = aslock.read();
        assert_eq!(*rg1 + *rg2, 2);
        drop(rg1);
        drop(rg2);
        // Both guards released their shard, so 2 writes (which wait on each
        // table in turn) don't hang.
        aslock.write().update_tables_closure(|t| *t += 1);
        aslock.write().update_tables_closure(|t| *t += 1);
        assert_eq!(*aslock.read(), 3);
    }

    #[test]
    fn read_guard_dropped_on_other_thread() {
        let aslock = AsLock::<i32>::new(1);
        let rg = aslock.read();
        thread::scope(|s| {
            s.spawn(move || {
                assert_eq!(*rg, 1);
                drop(rg);
            });
        });
        // The guard's shard was decremented by the other thread, so writes
        // don't hang waiting for it.
        aslock.write().update_tables_closure(|t| *t += 1);
        aslock.write().update_tables_closure(|t| *t += 1);
        assert_eq!(*aslock.read(), 3);
    }

    #[test]
    fn write_waits_for_old_read_guard() {
        use std::sync::atomic::AtomicBool;
        use std::time::Duration;

        let aslock = Arc::new(AsLock::<i32>::new(1));
        let rg = aslock.read();
        // The first write uses the other table, so it doesn't wait on `rg`,
        // but it swaps the tables so that `rg` now points to the standby table.
        aslock.write().update_tables_closure(|t| *t += 1);

        // Relaxed: this flag only reports progress, and the final check comes
        // after `join`, which orders the store before it.
        let wrote = Arc::new(AtomicBool::new(false));
        let writer = {
            let aslock = Arc::clone(&aslock);
            let wrote = Arc::clone(&wrote);
            thread::spawn(move || {
                aslock.write().update_tables_closure(|t| *t += 1);
                wrote.store(true, Ordering::Relaxed);
            })
        };

        thread::sleep(Duration::from_millis(50));
        assert!(!wrote.load(Ordering::Relaxed));
        // Old guard still sees the value from before the swap.
        assert_eq!(*rg, 1);
        drop(rg);

        assert!(writer.join().is_ok());
        assert!(wrote.load(Ordering::Relaxed));
        assert_eq!(*aslock.read(), 3);
    }
}
