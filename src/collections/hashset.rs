use crate::UpdateTables;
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

generate_collection! {
    <T> HashSet<T>;

    impl<T> AsLockWriteGuard<'_, T>
    where
        T: 'static + Eq + Hash + Clone + Send,
    {
        crate::forward_to_tables! {
            pub fn clear(&mut self);
            pub fn shrink_to_fit(&mut self);
            pub fn reserve(&mut self, additional: usize);
            pub fn insert(&mut self, value: T) -> bool;
            pub fn replace(&mut self, value: T) -> Option<T>;
            pub fn retain(&mut self, f: impl 'static + Clone + Send + FnMut(&T) -> bool);
        }

        pub fn remove<Q>(&mut self, value_like: Q) -> bool
        where
            T: Borrow<Q>,
            Q: 'static + Hash + Eq + Send,
        {
            self.update_tables_closure(move |table| table.remove(&value_like))
        }

        pub fn take<Q>(&mut self, value_like: Q) -> Option<T>
        where
            T: Borrow<Q>,
            Q: 'static + Hash + Eq + Send,
        {
            self.update_tables_closure(move |table| table.take(&value_like))
        }

        pub fn drain(&mut self) -> std::collections::hash_set::Drain<'_, T> {
            self.update_tables(Drain {})
        }
    }
}

#[cfg(test)]
#[path = "hashset_test.rs"]
mod test;
