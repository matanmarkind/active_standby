//! How do readers and writers coordinate which table is active and which is
//! standby?
//! - Each handle has its own reader, holding the active table and an epoch,
//!   which is odd while it has a read guard.
//! - A write guard holds a mutex lock, so there can only be 1 at a time.
//!
//! The reader side of the handshake:
//! - Read guard creation: increment its epoch (odd), load the table.
//! - Read guard drop: increment its epoch (even).
//!
//! The writer side of the handshake:
//! - Write guard drop: for each reader, swap their table then record the epoch.
//! - Write guard creation: wait for all readers to be off the standby table,
//!   based on the epoch recorded in the previous drop.
//!
//! Atomic orderings are validated with loom, see `tests/README.md`.
#[cfg(any(loom, miri))]
use crate::coverage;
use crate::types::*;
use std::collections::BTreeMap;
use std::fmt;

struct TableAndEpoch<T> {
    table: AtomicPtr<TrackedCell<T>>,
    // Only grows, by 2 per guard, which the Writer's wait relies on (see
    // `await_standby_table_free`). A u64 so that it can't wrap in practice.
    epoch: AtomicU64,
}

/// Updates applied to the standby table, waiting to be replayed on the other.
type OpsToReplay<T> = Vec<Box<dyn FnOnce(&mut T) + Send>>;

/// The shared state of all Readers. Used to synchronize between Readers and the
/// Writer.
type ReadersList<T> = Arc<Mutex<Readers<T>>>;

/// Every live Reader, by id.
///
/// Ids are never reused, so that an id in `Writer::blocking_readers` can't come
/// to name a new reader, which starts at epoch 0, and which the Writer could
/// wait on forever.
///
/// A `BTreeMap` so that readers are visited in the same order every time (see
/// `BlockingReaders`).
struct Readers<T> {
    by_id: BTreeMap<u64, Arc<TableAndEpoch<T>>>,
    // A u64 so that it can't overflow in practice.
    next_id: u64,
    // The Writer's `blocking_readers` while it waits for them, for
    // `writer_waits_on_this_thread`.
    #[cfg(debug_assertions)]
    waited_on: BlockingReaders,
}

impl<T> Readers<T> {
    fn new() -> Readers<T> {
        Readers {
            by_id: BTreeMap::new(),
            next_id: 0,
            #[cfg(debug_assertions)]
            waited_on: BlockingReaders::default(),
        }
    }

    /// Whether this thread holds a guard that a write waiting on `blocking`
    /// waits for: a guard of a reader in `blocking`, still at the epoch
    /// recorded there.
    #[cfg(debug_assertions)]
    fn this_thread_holds_guard_in(&self, blocking: &BlockingReaders) -> bool {
        blocking.iter().any(|(id, &first_epoch_after_swap)| {
            let Some(reader) = self.by_id.get(id) else {
                return false;
            };
            let slot = std::ptr::from_ref(&reader.epoch) as usize;
            holds_read_guard(|guard_slot, _| guard_slot == slot)
                && reader.epoch.load(Ordering::Relaxed) == first_epoch_after_swap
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
    // Shared with the Writer, which swaps the table and reads the epoch.
    sync_state: Arc<TableAndEpoch<T>>,

    // Used to remove self from `readers` on drop.
    id: u64,
    readers: ReadersList<T>,
}

/// Guard used for reading the active table.
pub struct AsLockReadGuard<'r, T> {
    active_table: TrackedRef<'r, T>,

    // Incremented on Drop.
    epoch: &'r AtomicU64,

    // `!Send` but `Sync`, for the reasons on `sync::AsLockReadGuard::_not_send`.
    _not_send: std::marker::PhantomData<std::sync::MutexGuard<'static, ()>>,
}

/// The panic message of `write` (and of `update_tables`) on a poisoned lock.
const POISONED: &str =
    "AsLockHandle is poisoned: an update panicked partway through, so the two tables may differ";

/// The state shared by all handles, behind the lock that keeps writes single
/// threaded.
struct Writer<T> {
    // Freed when the Writer is dropped, so it must outlive all Readers. Raw
    // pointers rather than `Box`es, since moving a `Box` asserts unique access
    // to its contents, invalidating the Readers' pointers into it.
    active_table: *mut TrackedCell<T>,
    standby_table: *mut TrackedCell<T>,

    ops_to_replay: OpsToReplay<T>,

    // Set while an update is applied to a table, so it stays set only if the
    // update panicked, possibly leaving the tables different. The write guard
    // then doesn't swap the tables, and every later `write` panics.
    poisoned: bool,

    readers: ReadersList<T>,

    // {reader_id : epoch at the last swap}, for readers that held a guard then
    // (so every epoch is odd). `write` waits for each to move past it.
    blocking_readers: BlockingReaders,
}

/// A fixed hasher, so the map is iterated in the same order every time: loom
/// needs every execution of a model to perform the same loads in the same
/// order.
type BlockingReaders = std::collections::HashMap<
    u64,
    u64,
    std::hash::BuildHasherDefault<std::collections::hash_map::DefaultHasher>,
>;

/// Like `Arc<RwLock>`, but not `Sync`: each thread/task should get its own
/// handle, via `clone`.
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
    // Declared before `writer`, so the Writer outlives all Readers (see
    // `Writer::drop`).
    reader: Reader<T>,
    writer: Arc<Mutex<Writer<T>>>,

    // Make un-sync.
    _not_sync: std::cell::UnsafeCell<fn(&T)>,

    // `Send` only when `Arc<RwLock<T>>` would be. Without this, `AsLockHandle`
    // would be `Send` whenever `T: Send`.
    _send_like_arc_rwlock: std::marker::PhantomData<std::sync::Arc<std::sync::RwLock<T>>>,
}

/// Guard used for updating the tables.
pub struct AsLockWriteGuard<'w, T> {
    writer: MutexGuard<'w, Writer<T>>,

    // No reader uses the standby table until the swap in `drop`.
    standby_table: TrackedMut<'w, T>,
}

impl<T> Reader<T> {
    /// Obtain a read guard to the active table. This never blocks.
    pub fn read(&self) -> AsLockReadGuard<'_, T> {
        let TableAndEpoch { table, epoch } = &*self.sync_state;
        let old_epoch = epoch.load(Ordering::Relaxed);
        assert_eq!(old_epoch % 2, 0, "Reader is not reentrant");

        // This is part of the handshake (see the TODO in `sync::AsLock::read`).
        epoch.store(old_epoch + 1, Ordering::Release);
        fence(Ordering::SeqCst);

        // SAFETY: The tables live until the Writer is dropped, which outlives
        // all Readers.
        let active_table = unsafe { &*table.load(Ordering::Acquire) };
        #[cfg(debug_assertions)]
        track_read_guard(
            std::ptr::from_ref(epoch) as usize,
            std::ptr::from_ref(active_table) as usize,
        );
        AsLockReadGuard {
            // SAFETY: The odd epoch keeps the Writer from mutating this table
            // until the guard is dropped.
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
        let old_epoch = self.epoch.load(Ordering::Relaxed);
        debug_assert_eq!(old_epoch % 2, 1);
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

// SAFETY: Writer owns the tables like the `Box`es they came from, so it is
// `Send` under the same condition.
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

    /// Creates a new `Reader`. Takes `&mut self` so that it can't race a swap
    /// and point the new Reader at the standby table.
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

    /// Hangs until no `AsLockReadGuard` points to the standby table.
    fn await_standby_table_free(&mut self) {
        #[cfg(any(loom, miri))]
        if self.blocking_readers.len() >= 2 {
            coverage::hit(coverage::Event::WriteWaitedOnMultipleReaders);
        }
        let mut backoff = Backoff::new();
        while !self.blocking_readers.is_empty() {
            #[cfg_attr(not(debug_assertions), expect(unused_mut))]
            let mut readers = self.readers.lock();
            self.blocking_readers.retain(|id, first_epoch_after_swap| {
                let epoch = match readers.by_id.get(id) {
                    None => {
                        // This Reader has been dropped.
                        #[cfg(any(loom, miri))]
                        coverage::hit(coverage::Event::WaitEndedOnReaderDropped);
                        return false;
                    }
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
            #[cfg(debug_assertions)]
            readers.waited_on.clone_from(&self.blocking_readers);
            // Dropping a Reader, which can end the wait, takes this lock.
            drop(readers);

            if !self.blocking_readers.is_empty() {
                #[cfg(any(loom, miri))]
                coverage::hit(coverage::Event::WriteBlocked);
                backoff.snooze();
            }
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
            reader,
            writer: Arc::new(Mutex::new(writer)),
            _not_sync: std::cell::UnsafeCell::new(|_| {}),
            _send_like_arc_rwlock: std::marker::PhantomData,
        }
    }

    /// Whether the Writer is waiting for a guard this thread holds, so that
    /// waiting for the Writer would deadlock. Only known in debug builds.
    #[cfg(debug_assertions)]
    fn writer_waits_on_this_thread(&self) -> bool {
        let readers = self.reader.readers.lock();
        readers.this_thread_holds_guard_in(&readers.waited_on)
    }

    #[cfg(not(debug_assertions))]
    #[expect(clippy::unused_self, reason = "only known in debug builds")]
    fn writer_waits_on_this_thread(&self) -> bool {
        false
    }

    /// Obtain a read guard to the active table. This is wait free.
    ///
    /// # Panics
    ///
    /// If this handle already has a read guard. For a second guard at once,
    /// use another handle.
    pub fn read(&self) -> AsLockReadGuard<'_, T> {
        self.reader.read()
    }

    /// Create a `AsLockWriteGuard` which is used to update the underlying tables.
    ///
    /// This function may be slow because:
    /// 1. Another `AsLockWriteGuard` exists.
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
        // Deref the guard once, so that its fields can be borrowed separately.
        let writer: &mut Writer<_> = &mut mg;
        assert!(!writer.poisoned, "{POISONED}");
        #[cfg(debug_assertions)]
        {
            let readers = writer.readers.lock();
            assert!(
                !readers.this_thread_holds_guard_in(&writer.blocking_readers),
                "{STALE_READ_GUARD}"
            );
        }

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
    /// defaults can differ (e.g. `HashMap`'s random hasher).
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
            reader,
            writer,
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
        d.field("standby_table", &*writer.standby_ref())
            .field("active_table", &*self.read())
            .finish()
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
        // Poisoned until the update returns (see `Writer::poisoned`).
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
    /// convenience. Only allows return values that own their data, since a
    /// borrowed one could be a `&mut` into one table, letting the tables
    /// diverge (see `UpdateTables`).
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

        // Deref the guard once, so that its fields can be borrowed separately.
        let writer: &mut Writer<_> = &mut self.writer;

        // Don't publish a half-updated table (see `Writer::poisoned`).
        if writer.poisoned {
            return;
        }

        assert!(writer.blocking_readers.is_empty());
        std::mem::swap(&mut writer.active_table, &mut writer.standby_table);

        for (&id, table_and_epoch) in &writer.readers.lock().by_id {
            // This is part of the handshake.
            table_and_epoch
                .table
                .store(writer.active_table, Ordering::Release);
            fence(Ordering::SeqCst);

            let first_epoch_after_swap = table_and_epoch.epoch.load(Ordering::Acquire);
            if first_epoch_after_swap % 2 != 0 {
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
