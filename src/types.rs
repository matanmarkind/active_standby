// Conditional compilation for using loom.
#[cfg(loom)]
pub(crate) use loom::hint::spin_loop;
#[cfg(loom)]
pub(crate) use loom::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
#[cfg(loom)]
pub(crate) use loom::sync::Arc;
#[cfg(loom)]
pub(crate) fn fence(ord: Ordering) {
    if let Ordering::Acquire = ord {
    } else {
        // FIXME: loom only supports acquire fences at the moment.
        // https://github.com/tokio-rs/loom/issues/117
        // let's at least not panic...
        // this may generate some false positives (`SeqCst` is stronger than `Acquire`
        // for example), and some false negatives (`Relaxed` is weaker than `Acquire`),
        // but it's the best we can do for the time being.
    }
    loom::sync::atomic::fence(Ordering::Acquire);
}

#[cfg(not(loom))]
pub(crate) use std::hint::spin_loop;
#[cfg(not(loom))]
pub(crate) use std::sync::atomic::{fence, AtomicPtr, AtomicUsize, Ordering};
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

// Wrap RwLock since loom and parking_lot have different APIs (loom poisons on
// error).
#[cfg(loom)]
pub type InnerRwLock<T> = loom::sync::RwLock<T>;
#[cfg(loom)]
pub type RwLockReadGuard<'r, T> = loom::sync::RwLockReadGuard<'r, T>;
#[cfg(loom)]
pub type RwLockWriteGuard<'w, T> = loom::sync::RwLockWriteGuard<'w, T>;

#[cfg(not(loom))]
pub type InnerRwLock<T> = parking_lot::RwLock<T>;
#[cfg(not(loom))]
pub type RwLockReadGuard<'r, T> = parking_lot::RwLockReadGuard<'r, T>;
#[cfg(not(loom))]
pub type RwLockWriteGuard<'w, T> = parking_lot::RwLockWriteGuard<'w, T>;

#[derive(Default)]
pub struct RwLock<T> {
    inner: InnerRwLock<T>,
}

impl<T> RwLock<T> {
    /// Returns `None` if the lock is write locked, or if a writer is waiting
    /// for existing readers to release it. Never waits for the writer.
    pub fn try_read(&self) -> Option<RwLockReadGuard<'_, T>> {
        #[cfg(loom)]
        return self.inner.try_read().ok();
        // Use `try_read_for` with a zero timeout instead of `try_read`. When
        // many readers contend on the lock word, `try_read` retries its CAS in
        // a tight loop, while `try_read_for` backs off between attempts like
        // `read` does (measurably faster with 14 concurrent readers). With a
        // zero timeout it never sleeps waiting for a writer; if one holds the
        // lock it gives up after a brief spin.
        #[cfg(not(loom))]
        return self.inner.try_read_for(std::time::Duration::ZERO);
    }

    pub fn write(&self) -> RwLockWriteGuard<'_, T> {
        #[cfg(loom)]
        return self.inner.write().unwrap();
        #[cfg(not(loom))]
        return self.inner.write();
    }

    pub fn new(t: T) -> RwLock<T> {
        RwLock {
            inner: InnerRwLock::new(t),
        }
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
