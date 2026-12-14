use crate::WriteGuard;
use std::borrow::Borrow;
use std::collections::BTreeSet;

/// `BTreeSet`'s methods that update the table, for the write guards of
/// `sync::collections::AsBTreeSet` and `unsync::collections::AsBTreeSetHandle`.
#[expect(
    clippy::redundant_closure_for_method_calls,
    reason = "as fn items, `BTreeSet`'s methods would need `T` to be `'static`"
)]
pub trait BTreeSetWriteGuardExt<T>: WriteGuard<Table = BTreeSet<T>> {
    fn insert(&mut self, value: T) -> bool
    where
        T: 'static + Ord + Clone + Send,
    {
        self.update_tables_with(value, BTreeSet::insert)
    }

    fn replace(&mut self, value: T) -> Option<T>
    where
        T: 'static + Ord + Clone + Send,
    {
        self.update_tables_with(value, BTreeSet::replace)
    }

    fn clear(&mut self) {
        self.update_tables_closure(|table| table.clear());
    }

    fn remove<Q>(&mut self, value_like: Q) -> bool
    where
        T: Ord + Borrow<Q>,
        Q: 'static + Ord + Send,
    {
        self.update_tables_closure(move |table| table.remove(&value_like))
    }

    fn take<Q>(&mut self, value_like: Q) -> Option<T>
    where
        T: Ord + Borrow<Q>,
        Q: 'static + Ord + Send,
    {
        self.update_tables_closure(move |table| table.take(&value_like))
    }

    fn append(&mut self, other: &mut BTreeSet<T>)
    where
        T: 'static + Ord + Clone + Send,
    {
        let other = std::mem::take(other);
        self.update_tables_with(other, |table, mut other| table.append(&mut other));
    }

    fn retain<F>(&mut self, f: F)
    where
        T: Ord,
        F: 'static + Clone + Send + FnMut(&T) -> bool,
    {
        self.update_tables_with(f, |table, f| table.retain(f));
    }
}

impl<T, G: WriteGuard<Table = BTreeSet<T>>> BTreeSetWriteGuardExt<T> for G {}

pub mod unsync {
    use std::collections::BTreeSet;

    pub type AsLockHandle<T> = crate::unsync::AsLockHandle<BTreeSet<T>>;
    pub type AsLockWriteGuard<'w, T> = crate::unsync::AsLockWriteGuard<'w, BTreeSet<T>>;
}

pub mod sync {
    use std::collections::BTreeSet;

    pub type AsLock<T> = crate::sync::AsLock<BTreeSet<T>>;
    pub type AsLockWriteGuard<'w, T> = crate::sync::AsLockWriteGuard<'w, BTreeSet<T>>;
}

#[cfg(all(test, not(miri)))]
#[path = "btreeset_test.rs"]
mod test;
