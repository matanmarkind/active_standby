/// This contains the primitives for building the unsync interface for
/// `active_standby`. The public interface is made up of:
/// - `AsLockHandle` - analagous to Arc<RwLock>.
/// - `AsLockWriteGuard` - analagous to `RwLockAsLockWriteGuard`.
/// - `AsLockReadGuard` - analagous to `RwLockReadGuard`.
///
/// A high level outline of how this is achieved and the required invariants to
/// guarantee safety:
///
/// To avoid the need for expensive synchronization, and guarantee the reader is
/// never blocked each reader will contain:
/// 1. An epoch counter, which is used for synchronization. This prevents Reader
///    from being Sync, requiring each task/thread to have its own Reader.
/// 2. A pointer to the `active_table` which is always usable.
///
/// This simplicity pushes the synchronization complexity onto the Writer, who
/// must handle the following responsibilities:
/// 1. Updating both tables. This involves mutating the standby table as updates
///    come in and storing updates to replay on the other table.
/// 2. Swapping the tables. This involves iterating over all readers and
///    updating the table they point to.
/// 3. The Writer must then wait to perform more updates until the new standby
///    table is free. The Readers only synchronize by incrementing their epoch
///    counter to allow the Writer to act properly.
/// 4. Create new Readers.
///
/// In order to wrap these together we expose the `AsLockHandle`, which is Send,
/// but not Sync, since each one holds its own reader. `AsLockHandle` must
/// guarantee that calls to Writer, which is shared between are tasks/threads,
/// are single threaded, as Writer does update the systems state. `AsLockHandle`
/// must also guarantee that Writer outlives all Readers since Writer owns the
/// tables.
#[cfg(any(loom, miri))]
use crate::coverage;
use crate::types::*;
use std::collections::BTreeMap;
use std::fmt;

struct TableAndEpoch<T> {
    table: AtomicPtr<TrackedCell<T>>,
    // Only grows, by 2 per guard, which the Writer's wait relies on (see
    // `await_standby_table_free`). A usize could wrap on a 32-bit target,
    // within an hour at a guard per microsecond. A u64 can't in practice: a
    // guard every nanosecond would take centuries.
    epoch: AtomicU64,
}

/// Updates applied to the standby table, waiting to be replayed on the other.
type OpsToReplay<T> = Vec<Box<dyn FnOnce(&mut T) + Send>>;

/// The shared state of all Readers. Used to synchronize between Readers and the
/// Writer.
type ReadersList<T> = Arc<Mutex<Readers<T>>>;

/// Every live Reader, by id.
///
/// Ids are never reused, so an id the Writer recorded in `blocking_readers`
/// refers to that same reader for as long as it lives, and to none once it is
/// dropped. A reused id would make the Writer wait on whichever new reader got
/// it, which starts at epoch 0, so the Writer would hang until that reader took
/// enough guards to pass the old reader's epoch, possibly forever.
///
/// A `BTreeMap`, not a `HashMap`, so that readers are visited in the same order
/// every time (see `BlockingReaders`).
struct Readers<T> {
    by_id: BTreeMap<u64, Arc<TableAndEpoch<T>>>,
    // A u64 can't overflow in practice: a new reader every nanosecond would
    // take centuries.
    next_id: u64,
    // Set while the Writer waits for readers, for `writer_waits_on_this_thread`.
    #[cfg(debug_assertions)]
    writer_waiting: bool,
}

impl<T> Readers<T> {
    fn new() -> Readers<T> {
        Readers {
            by_id: BTreeMap::new(),
            next_id: 0,
            #[cfg(debug_assertions)]
            writer_waiting: false,
        }
    }

    /// Whether this thread holds a guard of one of these readers that is on
    /// the standby table: its table is no longer its reader's.
    #[cfg(debug_assertions)]
    fn this_thread_holds_stale_guard(&self) -> bool {
        holds_read_guard(|epoch, table| {
            self.by_id.values().any(|reader| {
                // Relaxed: swaps store `table` under the readers lock, which
                // the caller holds.
                std::ptr::from_ref(&reader.epoch) as usize == epoch
                    && reader.table.load(Ordering::Relaxed) as usize != table
            })
        })
    }

    /// Adds a reader, and returns its id.
    fn insert(&mut self, reader: Arc<TableAndEpoch<T>>) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.by_id.insert(id, reader);
        id
    }
}

/// Interface used to gain non-blocking read access to one of the tables. One
/// per thread/task, not meant to be sync.
struct Reader<T> {
    // This readers state. Put behind an Arc since it is shared with the Writer
    // which must update the table on swap and read the epoch to synchronize.
    sync_state: Arc<TableAndEpoch<T>>,

    // Used to remove self from `readers` on drop.
    id: u64,

    // List of all readers, used on Drop.
    readers: ReadersList<T>,
}

/// Guard used for obtaining const access to the active table.
pub struct AsLockReadGuard<'r, T> {
    // Read by callers when dereferenceing the table. Tracked so that loom can
    // check that the Writer never mutates it at the same time (see
    // `TrackedCell`).
    active_table: TrackedRef<'r, T>,

    // Incremented on Drop.
    epoch: &'r AtomicU64,

    // `!Send` but `Sync`, for the reasons on `sync::AsLockReadGuard::_not_send`.
    _not_send: std::marker::PhantomData<std::sync::MutexGuard<'static, ()>>,
}

/// The panic message of `write` (and of `update_tables`) on a poisoned lock.
const POISONED: &str =
    "AsLockHandle is poisoned: an update panicked partway through, so the two tables may differ";

/// Interface for mutating the state of the system, primarily for updating the
/// tables.
struct Writer<T> {
    // The 2 tables. Writer owns the tables and so must outlive all Readers.
    // These are created on Writer construction, and while they are swapped,
    // they always point only to the 2 tables initially passed in, meaning they
    // remain valid pointers until Writer is dropped, which frees them.
    //
    // These are raw pointers (from `Box::into_raw`) rather than `Box<T>`
    // because Readers hold pointers into the tables. Moving or swapping a
    // `Box` asserts unique access to its contents, which would invalidate
    // those pointers (undefined behavior, caught by Miri).
    //
    // Each table is a `TrackedCell`, so that loom can check that readers and
    // the Writer never use the same one at once.
    active_table: *mut TrackedCell<T>,
    standby_table: *mut TrackedCell<T>,

    // Log of operations to be performed on the second table.
    //
    // During an AsLockWriteGuard's lifetime, it mutates the standby table, but leaves
    // the active one constant for reads. These tables are then swapped when
    // the AsLockWriteGuard is dropped. Therefore, the next time an AsLockWriteGuard is
    // created, the standby table it points to will still need to have these
    // updates applied to it to keep the tables sychronized.
    ops_to_replay: OpsToReplay<T>,

    // Set while an update is being applied to a table, and cleared once it
    // returns. It only stays set if the update panicked partway through,
    // which may leave that table half-updated, so that the two tables differ.
    // The AsLockWriteGuard then doesn't swap the tables, so readers keep the
    // active table, which the update never touched, and every later `write`
    // panics.
    //
    // A panic while an AsLockWriteGuard is held, but outside an update,
    // leaves both tables whole, so it doesn't poison the lock.
    poisoned: bool,

    // List of all readers. Used for:
    // - Creating new readers.
    // - Blocking AsLockWriteGuard creation due to existing reads.
    // - Updating the active_table on swap.
    readers: ReadersList<T>,

    // A record of readers and their epoch after the most recent swap.
    //
    // Filled by the AsLockWriteGuard when it is dropped, and used by the Writer to
    // block creation of a new AsLockWriteGuard until there are no AsLockReadGuards left
    // pointing to the standby table.
    //
    // {reader_id : first_epoch_after_swap}, only for readers that held a guard
    // at the swap, so every epoch here is odd.
    blocking_readers: BlockingReaders,
}

/// A fixed hasher instead of std's random one, so the map is iterated in the
/// same order every time. Each entry visited is an atomic load, and loom needs
/// every execution of a model to perform the same loads in the same order. The
/// keys are our own reader ids, so the hash flooding protection a random hasher
/// gives isn't needed.
type BlockingReaders = std::collections::HashMap<
    u64,
    u64,
    std::hash::BuildHasherDefault<std::collections::hash_map::DefaultHasher>,
>;

/// Public primitive for building lockess `active_standby` data structures. Give
/// users both read and write access to the tables.
///
/// It is worth noting that this data structure should not be shared across
/// threads/tasks. Rather think of it as closer to a parallel of `Arc<RwLock>`
/// than a plain `RwLock`. Meaning that each thread/task should get its own
/// `AsLockHandle` (via clone).
///
/// # Example
///
/// ```
/// use active_standby::unsync::AsLockHandle;
/// use std::thread;
///
/// let handle = AsLockHandle::new(vec![1]);
/// let handle2 = handle.clone();
///
/// let reader = thread::spawn(move || {
///     while *handle2.read() != vec![1, 2] {
///         thread::yield_now();
///     }
/// });
///
/// handle.write().update_tables_closure(|table| table.push(2));
/// reader.join().unwrap();
/// ```
///
/// # Sharing large entries
///
/// Both tables hold a copy of the data. If the entries are large, wrap them in
/// an `Arc` so both tables share 1 copy. Replace the `Arc` in the table instead
/// of mutating the shared value, since the update runs once per table.
///
/// ```
/// use active_standby::unsync::AsLockHandle;
/// use std::sync::Arc;
///
/// let handle = AsLockHandle::new(vec![Arc::new(1)]);
/// let two = Arc::new(2);
/// handle.write().update_tables_closure(move |table| table[0] = Arc::clone(&two));
/// assert_eq!(*handle.read()[0], 2);
/// ```
pub struct AsLockHandle<T> {
    writer: Arc<Mutex<Writer<T>>>,
    reader: Reader<T>,

    // Make un-sync.
    _not_sync: std::cell::UnsafeCell<fn(&T)>,

    // Make `Send` only when `Arc<RwLock<T>>` would be, i.e. `T: Send + Sync`.
    // Handles on different threads read the same table concurrently (needs
    // `Sync`) and any of them may update it or drop it last (needs `Send`).
    // Without this, the `AtomicPtr<T>` in each Reader, which is `Send + Sync`
    // for any `T`, would only require `T: Send`.
    _send_like_arc_rwlock: std::marker::PhantomData<std::sync::Arc<std::sync::RwLock<T>>>,
}

/// Interface for updating the tables. Produced by the `AsLockHandle`, not the
/// Writer.
pub struct AsLockWriteGuard<'w, T> {
    writer: MutexGuard<'w, Writer<T>>,

    // The standby table. `write` waited for all readers to leave it, and none
    // can start using it until the swap in `drop`, so this is the only
    // reference to it.
    standby_table: TrackedMut<'w, T>,
}

impl<T> Reader<T> {
    /// Obtain a read guard with which to inspect the active table.
    ///
    /// This should never block free since there is nothing to lock, and the
    /// Writer is responsible for never mutating the table that an `AsLockReadGuard`
    /// points to.
    ///
    /// The steps involved are:
    /// 1. Arc dereference to shared state.
    /// 2. `AtomicU64` increment to lock the table.
    /// 3. `AtomicPtr` load to the table.
    pub fn read(&self) -> AsLockReadGuard<'_, T> {
        // 1. Load the shared state.
        let TableAndEpoch { table, epoch } = &*self.sync_state;

        // 2. Lock the active table.
        //
        // Relaxed: only the thread holding this reader's handle stores `epoch`,
        // and moving the handle synchronizes.
        let old_epoch = epoch.load(Ordering::Relaxed);
        assert_eq!(old_epoch % 2, 0, "Reader is not reentrant");

        // The reader must update the epoch before taking the table. This
        // effectively locks the active_table, making it safe for the reader to
        // proceed knowing that the Writer will not be able to access this table
        // until epoch is incremented again.
        //
        // This is one half of a handshake with the Writer's swap (see
        // `AsLockWriteGuard::drop`). Each side stores one location and then
        // loads the other's: we store `epoch` then load `table`, the Writer
        // stores `table` then loads `epoch`. A SeqCst fence between the store
        // and the load, on both sides, guarantees at least one side sees the
        // other's store: either the Writer sees our odd epoch and waits for
        // us, or we load the new table. Without the fences both loads could
        // miss, and we'd read the table the Writer is about to mutate. Fences
        // rather than SeqCst accesses because loom only models the former
        // (see the TODO in `sync::AsLock::read`).
        //
        // Release: a Writer may see this odd epoch but not the even one our
        // previous guard's drop stored, so this store must publish that guard's
        // reads.
        epoch.store(old_epoch + 1, Ordering::Release);
        fence(Ordering::SeqCst);

        // 3. Atomic load of the active table. The actual dereference will
        //    happen when the user makes use the the AsLockReadGuard.
        //
        // SAFETY: Memory safety (valid pointer) is guaranteed by
        // AsLockHandle/Writer, which enforce that the tables are created before
        // any Reader exists and dropped only after all readers. Further the
        // tables themselves are never moved in memory.
        //
        // SAFETY: Thread safety is what must be handled by us manually. The
        // `epoch` counter by the Reader and `await_standby_table_free` by the
        // Writer.
        //
        // Acquire, to pair with the Writer's Release swap so that we see the
        // updates it made to this table. The handshake's ordering comes from
        // the fence above, so this needn't be SeqCst.
        let active_table = unsafe { &*table.load(Ordering::Acquire) };
        #[cfg(debug_assertions)]
        track_read_guard(
            std::ptr::from_ref(epoch) as usize,
            std::ptr::from_ref(active_table) as usize,
        );
        AsLockReadGuard {
            // SAFETY: See above: the epoch keeps the Writer from mutating this
            // table until the guard is dropped.
            active_table: unsafe { active_table.read() },
            epoch,
            _not_send: std::marker::PhantomData,
        }
    }
}

impl<T> Drop for Reader<T> {
    /// Remove the reader from the shared state list.
    fn drop(&mut self) {
        self.readers.lock().by_id.remove(&self.id);
    }
}

#[expect(
    clippy::missing_fields_in_debug,
    reason = "prints a summary (reader count, queued ops) instead of raw pointers and locks"
)]
impl<T: fmt::Debug> fmt::Debug for Reader<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reader")
            .field("num_readers", &self.readers.lock().by_id.len())
            .field("active_table", &*self.read())
            .finish()
    }
}

impl<T> Drop for AsLockReadGuard<'_, T> {
    /// Update the epoch counter to notify the Writer that we are done using the
    /// active table and so it is available for use as the new standby table.
    fn drop(&mut self) {
        // The writer may mutate the table as soon as the epoch says we're done.
        self.active_table.end();
        // Relaxed: this thread stored the odd epoch when it took the guard.
        let old_epoch = self.epoch.load(Ordering::Relaxed);
        debug_assert_eq!(old_epoch % 2, 1);
        // Release is required: it pairs with the Writer's Acquire loads of
        // `epoch`, so once the Writer sees this store, our reads of the table
        // happen before its next mutation of it. With Relaxed, those reads
        // could still be in progress while the Writer mutates the table.
        self.epoch.store(old_epoch + 1, Ordering::Release);
        #[cfg(debug_assertions)]
        untrack_read_guard(std::ptr::from_ref(self.epoch) as usize);
    }
}

impl<T> std::ops::Deref for AsLockReadGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        &self.active_table
    }
}

impl<T: fmt::Debug> fmt::Debug for AsLockReadGuard<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

// SAFETY: The raw table pointers are the only reason Writer isn't
// automatically `Send`. Writer owns the tables exactly like the `Box<T>`s they
// came from, so it is `Send` under the same condition as `Box<T>`. All other
// fields are `Send`.
unsafe impl<T: Send> Send for Writer<T> {}

impl<T> Drop for Writer<T> {
    fn drop(&mut self) {
        // SAFETY: Both pointers came from `Box::into_raw` in `from_identical`
        // and are only ever swapped, so they are valid and distinct. Writer
        // outlives all Readers, so nothing else references the tables.
        unsafe {
            let _active_table = Box::from_raw(self.active_table);
            let _standby_table = Box::from_raw(self.standby_table);
        }
    }
}

impl<T> Writer<T> {
    /// Create a `Writer` which will be the owner of the active and standby
    /// tables. t1 & t2 must be identical; this is left to the caller to
    /// enforce.
    pub fn from_identical(t1: T, t2: T) -> Writer<T> {
        Writer {
            active_table: Box::into_raw(Box::new(TrackedCell::new(t1))),
            standby_table: Box::into_raw(Box::new(TrackedCell::new(t2))),
            ops_to_replay: vec![],
            poisoned: false,
            readers: Arc::new(Mutex::new(Readers::new())),
            blocking_readers: BlockingReaders::default(),
        }
    }

    /// Creates a new `Reader`.
    ///
    /// Note that `Reader` creation is somewhat delicate since if it races with
    /// a swap, we may have a `Reader` pointing to the `standby_table`. This is
    /// covered though since Writer single threaded (enforced by `AsLockHandle`).
    pub fn new_reader(&mut self) -> Reader<T> {
        #[cfg(any(loom, miri))]
        if !self.blocking_readers.is_empty() {
            coverage::hit(coverage::Event::NewReaderWhileWaitPending);
        }
        let readers = Arc::clone(&self.readers);

        let sync_state = Arc::new(TableAndEpoch {
            table: AtomicPtr::new(self.active_table),
            epoch: AtomicU64::new(0),
        });
        let id = readers.lock().insert(Arc::clone(&sync_state));

        Reader {
            sync_state,
            id,
            readers,
        }
    }

    /// Shared access to the standby table, while no `AsLockWriteGuard` exists
    /// (a write guard reads it through its own handle instead).
    fn standby_ref(&self) -> TrackedRef<'_, T> {
        // SAFETY: The pointer is valid for the Writer's lifetime. Only an
        // AsLockWriteGuard mutates the standby table, and none exists while
        // this borrow of the Writer is alive.
        unsafe { (*self.standby_table).read() }
    }

    /// Hangs until the standby table is free of `AsLockReadGuards` which point to it.
    /// This means that the Writer can produce an `AsLockWriteGuard` to it and perform
    /// updates.
    fn await_standby_table_free(&mut self) {
        #[cfg(any(loom, miri))]
        if self.blocking_readers.len() >= 2 {
            coverage::hit(coverage::Event::WriteWaitedOnMultipleReaders);
        }
        while !self.blocking_readers.is_empty() {
            #[cfg_attr(not(debug_assertions), expect(unused_mut))]
            let mut readers = self.readers.lock();
            #[cfg(debug_assertions)]
            {
                readers.writer_waiting = true;
            }
            self.blocking_readers.retain(|id, first_epoch_after_swap| {
                let epoch = match readers.by_id.get(id) {
                    None => {
                        // This Reader has been dropped.
                        #[cfg(any(loom, miri))]
                        coverage::hit(coverage::Event::WaitEndedOnReaderDropped);
                        return false;
                    }
                    // Acquire is required, to pair with the Release store in
                    // `AsLockReadGuard::drop` (see there), or in `Reader::read`
                    // if the next guard was already taken.
                    Some(table_and_epoch) => table_and_epoch.epoch.load(Ordering::Acquire),
                };

                let keep = epoch <= *first_epoch_after_swap;
                #[cfg(any(loom, miri))]
                if !keep {
                    if epoch == *first_epoch_after_swap + 1 {
                        coverage::hit(coverage::Event::WaitEndedOnGuardDrop);
                    } else {
                        coverage::hit(coverage::Event::WaitEndedOnLaterGuard);
                    }
                }
                keep
            });

            if !self.blocking_readers.is_empty() {
                #[cfg(any(loom, miri))]
                coverage::hit(coverage::Event::WriteBlocked);
                // Instead of just busy looping we will (potentially) yield this
                // thread and come back when the OS returns to us.
                spin_loop();
            }
        }
        #[cfg(debug_assertions)]
        {
            self.readers.lock().writer_waiting = false;
        }
    }
}

#[expect(
    clippy::missing_fields_in_debug,
    reason = "prints a summary (reader count, queued ops) instead of raw pointers and locks"
)]
impl<T> std::fmt::Debug for Writer<T>
where
    T: std::fmt::Debug,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Writer")
            .field("num_readers", &self.readers.lock().by_id.len())
            .field("ops_to_replay", &self.ops_to_replay.len())
            .field("standby_table", &*self.standby_ref())
            .finish()
    }
}

impl<T> AsLockHandle<T> {
    /// Create an `AsLockHandle`. t1 & t2 must be identical; this is left to the
    /// caller to enforce.
    pub fn from_identical(t1: T, t2: T) -> AsLockHandle<T> {
        let mut writer = Writer::from_identical(t1, t2);
        let reader = writer.new_reader();

        AsLockHandle {
            writer: Arc::new(Mutex::new(writer)),
            reader,
            _not_sync: std::cell::UnsafeCell::new(|_| {}),
            _send_like_arc_rwlock: std::marker::PhantomData,
        }
    }

    /// Whether the Writer is waiting for a guard this thread holds, so that
    /// waiting for the Writer would deadlock. Only known in debug builds.
    #[cfg(debug_assertions)]
    fn writer_waits_on_this_thread(&self) -> bool {
        let readers = self.reader.readers.lock();
        readers.writer_waiting && readers.this_thread_holds_stale_guard()
    }

    #[cfg(not(debug_assertions))]
    #[expect(clippy::unused_self, reason = "only known in debug builds")]
    fn writer_waits_on_this_thread(&self) -> bool {
        false
    }

    /// Obtain a read guard with which to inspect the active table.
    ///
    /// This is wait free since there is nothing to lock, and the Writer is
    /// responsible for never mutating the table that an `AsLockReadGuard` points to.
    pub fn read(&self) -> AsLockReadGuard<'_, T> {
        self.reader.read()
    }

    /// Create a `AsLockWriteGuard` which is used to update the underlying tables.
    ///
    /// This function may be slow because:
    /// 1. Another `AsLockWriteGuard` exists. In practice this means lock contention on
    ///    `writer`.
    /// 2. A `AsLockReadGuard` still points to the standby table, meaning that this
    ///    `AsLockReadGuard` came into existence before the last `AsLockWriteGuard` was
    ///    dropped.
    /// 3. Replaying all of the updates that were applied to the last
    ///    `AsLockWriteGuard`.
    ///
    /// # Deadlocks
    ///
    /// If the calling thread holds a read guard taken before the last write
    /// guard was dropped, since this waits for those to drop. Debug builds
    /// panic instead.
    ///
    /// # Panics
    ///
    /// If the calling thread holds this lock's write guard, through any handle.
    ///
    /// If the lock is poisoned: an earlier update panicked partway through
    /// updating a table, so the two tables may differ. Readers are unaffected:
    /// they keep seeing the table from before that update. A panic while
    /// holding a write guard, but outside an update, doesn't poison the lock.
    ///
    /// Replaying the last write guard's updates can also panic, if one of them
    /// panics on its second application. That poisons the lock too.
    pub fn write(&self) -> AsLockWriteGuard<'_, T> {
        let mut mg = self
            .writer
            .lock_unless(|| self.writer_waits_on_this_thread());
        // Explicitly cast MutexGuard into Writer in order for split borrowing
        // to work. Without this line the compiler thinks that the borrow of
        // standby_table and ops_to_replay are conflicting mutable borrows
        // https://doc.rust-lang.org/nomicon/borrow-splitting.html
        let writer: &mut Writer<_> = &mut mg;
        assert!(!writer.poisoned, "{POISONED}");
        #[cfg(debug_assertions)]
        assert!(
            !writer.readers.lock().this_thread_holds_stale_guard(),
            "{STALE_READ_GUARD}"
        );

        // Wait until the standby table is free of AsLockReadGuards so it is safe to
        // update. The Acquire loads of `epoch`, here and in
        // `AsLockWriteGuard::drop`, keep the mutations below from being moved
        // before them, by the compiler or the CPU.
        writer.await_standby_table_free();

        // SAFETY: The pointer is valid for the Writer's lifetime, we hold the
        // Writer lock, and no AsLockReadGuard points to the standby table.
        let mut standby_table = unsafe { (*writer.standby_table).write() };

        // Bring the standby table up to date, it should now match the active
        // table. Poisoned until the replay finishes (see `Writer::poisoned`).
        writer.poisoned = true;
        for op in writer.ops_to_replay.drain(..) {
            op(&mut standby_table);
        }
        writer.ops_to_replay.clear();
        writer.poisoned = false;

        AsLockWriteGuard {
            writer: mg,
            standby_table,
        }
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
}

impl<T> AsLockHandle<T>
where
    T: Clone,
{
    pub fn new(t: T) -> AsLockHandle<T> {
        Self::from_identical(t.clone(), t)
    }
}

impl<T> Default for AsLockHandle<T>
where
    T: Default + Clone,
{
    /// Clones one `T::default()` rather than calling it twice, because two
    /// defaults can differ: each `HashMap::default()` gets its own random
    /// hasher, so the two tables would iterate in different orders.
    fn default() -> AsLockHandle<T> {
        Self::new(T::default())
    }
}

impl<T> Clone for AsLockHandle<T> {
    /// # Panics
    ///
    /// If the calling thread holds this lock's write guard, through any handle.
    ///
    /// # Deadlocks
    ///
    /// If the calling thread holds a read guard that a [`AsLockHandle::write`]
    /// in progress on another thread waits for, since this takes the lock that
    /// `write` holds. Debug builds panic instead.
    fn clone(&self) -> AsLockHandle<T> {
        let writer = Arc::clone(&self.writer);
        let reader = writer
            .lock_unless(|| self.writer_waits_on_this_thread())
            .new_reader();
        AsLockHandle {
            writer,
            reader,
            _not_sync: std::cell::UnsafeCell::new(|_| {}),
            _send_like_arc_rwlock: std::marker::PhantomData,
        }
    }
}

#[expect(
    clippy::missing_fields_in_debug,
    reason = "prints a summary (reader count, queued ops) instead of raw pointers and locks"
)]
impl<T> std::fmt::Debug for AsLockHandle<T>
where
    T: std::fmt::Debug,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let writer = self
            .writer
            .lock_unless(|| self.writer_waits_on_this_thread());
        let num_readers = writer.readers.lock().by_id.len();
        let num_ops_to_replay = writer.ops_to_replay.len();
        let mut d = f.debug_struct("AsLockHandle");
        d.field("num_readers", &num_readers)
            .field("num_ops_to_replay", &num_ops_to_replay);
        if writer.poisoned {
            // The standby table below may be half-updated.
            d.field("poisoned", &true);
        }
        // No nead to `await_standby_table_free` since this is a read, so
        // doesn't interfere with other readers, and is under the write lock,
        // so protected from data races.
        d.field("standby_table", &*writer.standby_ref())
            .field("active_table", &*self.read())
            .finish()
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
    /// and the lock is poisoned (see `AsLockHandle::write`).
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
        let res = update.apply_first(&mut self.standby_table);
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
    /// the lock is poisoned (see `AsLockHandle::write`).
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
    /// the lock is poisoned (see `AsLockHandle::write`).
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
        // Readers may use the table as soon as the tables are swapped.
        self.standby_table.end();

        // Explicitly cast mg into the InnerWriter that it guards in order for
        // split borrowing to work. Without this line the compiler thinks that
        // the usage of readers and blocking_readers are conflicting mutable borrows
        // https://doc.rust-lang.org/nomicon/borrow-splitting.html
        let writer: &mut Writer<_> = &mut self.writer;

        // An update panicked partway, so the standby table may be
        // half-updated. Don't publish it: readers keep the active table, which
        // this guard never touched (see `Writer::poisoned`).
        if writer.poisoned {
            return;
        }

        assert!(writer.blocking_readers.is_empty());

        // Swap the active and standby tables according to the Writer's
        // accounting.
        std::mem::swap(&mut writer.active_table, &mut writer.standby_table);

        for (&id, table_and_epoch) in &writer.readers.lock().by_id {
            // Swap the active table for each Reader.
            //
            // Release: a Reader that loads the new pointer must see our updates
            // to that table.
            table_and_epoch
                .table
                .store(writer.active_table, Ordering::Release);

            // Make sure that swap occurs before recording the epoch. This is the
            // Writer's half of the handshake in `Reader::read`, and must be a
            // SeqCst fence: Acquire/Release can't keep a store from being
            // reordered after a later load.
            fence(Ordering::SeqCst);

            // Once the tables have been swapped, record the epoch of each
            // reader so that we will know if it is safe to update the new
            // standby table.
            //
            // Acquire is required: if the epoch is even, the next write
            // mutates this reader's old table without waiting, so this load
            // must pair with the Release in `AsLockReadGuard::drop` to order
            // the reader's reads before that.
            let first_epoch_after_swap = table_and_epoch.epoch.load(Ordering::Acquire);
            if first_epoch_after_swap % 2 != 0 {
                // If the epoch is even, it means that there is no AsLockReadGuard
                // active.
                writer.blocking_readers.insert(id, first_epoch_after_swap);
            }
        }
    }
}

impl<T> std::ops::Deref for AsLockWriteGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        &self.standby_table
    }
}

impl<T> std::fmt::Debug for AsLockWriteGuard<'_, T>
where
    T: std::fmt::Debug,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AsLockWriteGuard")
            .field("num_readers", &self.writer.readers.lock().by_id.len())
            .field("ops_to_replay", &self.writer.ops_to_replay.len())
            .field("standby_table", &**self)
            .finish()
    }
}

#[cfg(test)]
#[path = "unsync_test.rs"]
mod test;
