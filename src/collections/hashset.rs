use crate::UpdateTables;
use std::borrow::Borrow;
use std::collections::HashSet;
use std::hash::Hash;

struct Insert<T> {
    value: T,
}

impl<'a, T> UpdateTables<'a, HashSet<T>, bool> for Insert<T>
where
    T: Eq + Hash + Clone,
{
    fn apply_first(&mut self, table: &'a mut HashSet<T>) -> bool {
        table.insert(self.value.clone())
    }
    fn apply_second(self, table: &mut HashSet<T>) {
        // Move the value instead of cloning.
        table.insert(self.value);
    }
}

struct Replace<T> {
    value: T,
}

impl<'a, T> UpdateTables<'a, HashSet<T>, Option<T>> for Replace<T>
where
    T: Eq + Hash + Clone,
{
    fn apply_first(&mut self, table: &'a mut HashSet<T>) -> Option<T> {
        table.replace(self.value.clone())
    }
    fn apply_second(self, table: &mut HashSet<T>) {
        // Move the value instead of cloning.
        table.replace(self.value);
    }
}

struct Retain<T, F>
where
    F: 'static + Clone + FnMut(&T) -> bool,
{
    f: F,
    _compile_k_v: std::marker::PhantomData<T>,
}

impl<'a, T, F> UpdateTables<'a, HashSet<T>, ()> for Retain<T, F>
where
    T: Eq + Hash,
    F: 'static + Clone + FnMut(&T) -> bool,
{
    fn apply_first(&mut self, table: &'a mut HashSet<T>) {
        table.retain(self.f.clone());
    }

    fn apply_second(self, table: &mut HashSet<T>) {
        table.retain(self.f);
    }
}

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

/// Implementation of `HashSet` for use in the `active_standby` model.
/// `lockless::AsLockHandle<T>`, should function similarly to
/// `Arc<RwLock<HashSet<T>>>`.
pub mod lockless {
    use super::*;
    crate::generate_lockless_aslockhandle!(HashSet<T>);

    impl<'a, T> AsLockWriteGuard<'_, T>
    where
        T: 'static + Eq + Hash + Clone + Send,
    {
        pub fn clear(&mut self) {
            self.guard.update_tables_closure(HashSet::clear);
        }

        pub fn shrink_to_fit(&mut self) {
            self.guard.update_tables_closure(HashSet::shrink_to_fit);
        }

        pub fn reserve(&mut self, additional: usize) {
            self.guard
                .update_tables_closure(move |table| table.reserve(additional));
        }

        pub fn insert(&mut self, value: T) -> bool {
            self.guard.update_tables(Insert { value })
        }

        pub fn replace(&mut self, value: T) -> Option<T> {
            self.guard.update_tables(Replace { value })
        }

        pub fn remove<Q>(&mut self, value_like: Q) -> bool
        where
            T: Borrow<Q>,
            Q: 'static + Hash + Eq + Send,
        {
            self.guard
                .update_tables_closure(move |table| table.remove(&value_like))
        }

        pub fn take<Q>(&mut self, value_like: Q) -> Option<T>
        where
            T: Borrow<Q>,
            Q: 'static + Hash + Eq + Send,
        {
            self.guard
                .update_tables_closure(move |table| table.take(&value_like))
        }

        pub fn retain<F>(&mut self, f: F)
        where
            F: 'static + Send + Clone + FnMut(&T) -> bool,
        {
            self.guard.update_tables(Retain {
                f,
                _compile_k_v: std::marker::PhantomData,
            });
        }

        pub fn drain(&'a mut self) -> std::collections::hash_set::Drain<'a, T> {
            self.guard.update_tables(Drain {})
        }
    }
}

/// Implementation of `HashSet` for use in the `active_standby` model.
/// `sync::AsLock<T>`, should function similarly to `RwLock<HashSet<T>>`.
pub mod sync {
    use super::*;
    crate::generate_sync_aslock!(HashSet<T>);

    impl<'a, T> AsLockWriteGuard<'_, T>
    where
        T: 'static + Eq + Hash + Clone + Send,
    {
        pub fn clear(&mut self) {
            self.guard.update_tables_closure(HashSet::clear);
        }

        pub fn shrink_to_fit(&mut self) {
            self.guard.update_tables_closure(HashSet::shrink_to_fit);
        }

        pub fn reserve(&mut self, additional: usize) {
            self.guard
                .update_tables_closure(move |table| table.reserve(additional));
        }

        pub fn insert(&mut self, value: T) -> bool {
            self.guard.update_tables(Insert { value })
        }

        pub fn replace(&mut self, value: T) -> Option<T> {
            self.guard.update_tables(Replace { value })
        }

        pub fn remove<Q>(&mut self, value_like: Q) -> bool
        where
            T: Borrow<Q>,
            Q: 'static + Hash + Eq + Send,
        {
            self.guard
                .update_tables_closure(move |table| table.remove(&value_like))
        }

        pub fn take<Q>(&mut self, value_like: Q) -> Option<T>
        where
            T: Borrow<Q>,
            Q: 'static + Hash + Eq + Send,
        {
            self.guard
                .update_tables_closure(move |table| table.take(&value_like))
        }

        pub fn retain<F>(&mut self, f: F)
        where
            F: 'static + Send + Clone + FnMut(&T) -> bool,
        {
            self.guard.update_tables(Retain {
                f,
                _compile_k_v: std::marker::PhantomData,
            });
        }

        pub fn drain(&'a mut self) -> std::collections::hash_set::Drain<'a, T> {
            self.guard.update_tables(Drain {})
        }
    }
}

#[cfg(test)]
#[path = "hashset_test.rs"]
mod test;
