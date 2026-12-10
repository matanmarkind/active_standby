use crate::{UpdateTables, WriteGuard};
use std::borrow::Borrow;
use std::collections::HashSet;
use std::hash::Hash;

struct Drain {}

impl<'a, T> UpdateTables<'a, HashSet<T>, std::collections::hash_set::Drain<'a, T>> for Drain {
    fn apply_first(
        &mut self,
        table: &'a mut HashSet<T>,
    ) -> std::collections::hash_set::Drain<'a, T> {
        table.drain()
    }

    fn apply_second(mut self, table: &mut HashSet<T>) {
        self.apply_first(table);
    }
}

/// `HashSet`'s methods that update the table, for the write guards of
/// `sync::collections::AsHashSet` and `unsync::collections::AsHashSetHandle`.
#[expect(
    clippy::redundant_closure_for_method_calls,
    reason = "as fn items, `HashSet`'s methods would need `T` to be `'static`"
)]
pub trait HashSetWriteGuardExt<T>: WriteGuard<Table = HashSet<T>> {
    fn clear(&mut self) {
        self.update_tables_closure(|table| table.clear());
    }

    fn shrink_to_fit(&mut self)
    where
        T: Eq + Hash,
    {
        self.update_tables_closure(|table| table.shrink_to_fit());
    }

    fn reserve(&mut self, additional: usize)
    where
        T: Eq + Hash,
    {
        self.update_tables_closure(move |table| table.reserve(additional));
    }

    fn insert(&mut self, value: T) -> bool
    where
        T: 'static + Eq + Hash + Clone + Send,
    {
        self.update_tables_with(value, HashSet::insert)
    }

    fn replace(&mut self, value: T) -> Option<T>
    where
        T: 'static + Eq + Hash + Clone + Send,
    {
        self.update_tables_with(value, HashSet::replace)
    }

    fn remove<Q>(&mut self, value_like: Q) -> bool
    where
        T: Eq + Hash + Borrow<Q>,
        Q: 'static + Hash + Eq + Send,
    {
        self.update_tables_closure(move |table| table.remove(&value_like))
    }

    fn take<Q>(&mut self, value_like: Q) -> Option<T>
    where
        T: Eq + Hash + Borrow<Q>,
        Q: 'static + Hash + Eq + Send,
    {
        self.update_tables_closure(move |table| table.take(&value_like))
    }

    fn retain<F>(&mut self, f: F)
    where
        F: 'static + Clone + Send + FnMut(&T) -> bool,
    {
        self.update_tables_with(f, |table, f| table.retain(f));
    }

    fn drain(&mut self) -> std::collections::hash_set::Drain<'_, T> {
        self.update_tables(Drain {})
    }
}

impl<T, G: WriteGuard<Table = HashSet<T>>> HashSetWriteGuardExt<T> for G {}

pub mod unsync {
    use std::collections::HashSet;

    pub type AsLockHandle<T> = crate::unsync::AsLockHandle<HashSet<T>>;
    pub type AsLockWriteGuard<'w, T> = crate::unsync::AsLockWriteGuard<'w, HashSet<T>>;
}

pub mod sync {
    use std::collections::HashSet;

    pub type AsLock<T> = crate::sync::AsLock<HashSet<T>>;
    pub type AsLockWriteGuard<'w, T> = crate::sync::AsLockWriteGuard<'w, HashSet<T>>;
}

#[cfg(all(test, not(miri)))]
#[path = "hashset_test.rs"]
mod test;
