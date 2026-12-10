use crate::{UpdateTables, WriteGuard};
use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;

struct Drain {}

impl<'a, K, V> UpdateTables<'a, HashMap<K, V>, std::collections::hash_map::Drain<'a, K, V>>
    for Drain
{
    fn apply_first(
        &mut self,
        table: &'a mut HashMap<K, V>,
    ) -> std::collections::hash_map::Drain<'a, K, V> {
        table.drain()
    }
    fn apply_second(mut self, table: &mut HashMap<K, V>) {
        self.apply_first(table);
    }
}

/// `HashMap`'s methods that update the table, for the write guards of
/// `sync::collections::AsHashMap` and `unsync::collections::AsHashMapHandle`.
#[expect(
    clippy::redundant_closure_for_method_calls,
    reason = "as fn items, `HashMap`'s methods would need `K` and `V` to be `'static`"
)]
pub trait HashMapWriteGuardExt<K, V>: WriteGuard<Table = HashMap<K, V>> {
    fn insert(&mut self, key: K, value: V) -> Option<V>
    where
        K: 'static + Eq + Hash + Clone + Send,
        V: 'static + Clone + Send,
    {
        self.update_tables_with((key, value), |table, (key, value)| table.insert(key, value))
    }

    fn clear(&mut self) {
        self.update_tables_closure(|table| table.clear());
    }

    fn remove<Q>(&mut self, key_like: Q) -> Option<V>
    where
        K: Eq + Hash + Borrow<Q>,
        Q: 'static + Hash + Eq + Send,
    {
        self.update_tables_closure(move |table| table.remove(&key_like))
    }

    fn remove_entry<Q>(&mut self, key_like: Q) -> Option<(K, V)>
    where
        K: Eq + Hash + Borrow<Q>,
        Q: 'static + Hash + Eq + Send,
    {
        self.update_tables_closure(move |table| table.remove_entry(&key_like))
    }

    fn reserve(&mut self, additional: usize)
    where
        K: Eq + Hash,
    {
        self.update_tables_closure(move |table| table.reserve(additional));
    }

    fn shrink_to_fit(&mut self)
    where
        K: Eq + Hash,
    {
        self.update_tables_closure(|table| table.shrink_to_fit());
    }

    fn drain(&mut self) -> std::collections::hash_map::Drain<'_, K, V> {
        self.update_tables(Drain {})
    }

    fn retain<F>(&mut self, f: F)
    where
        F: 'static + Clone + Send + FnMut(&K, &mut V) -> bool,
    {
        self.update_tables_with(f, |table, f| table.retain(f));
    }
}

impl<K, V, G: WriteGuard<Table = HashMap<K, V>>> HashMapWriteGuardExt<K, V> for G {}

pub mod unsync {
    use std::collections::HashMap;

    pub type AsLockHandle<K, V> = crate::unsync::AsLockHandle<HashMap<K, V>>;
    pub type AsLockWriteGuard<'w, K, V> = crate::unsync::AsLockWriteGuard<'w, HashMap<K, V>>;
}

pub mod sync {
    use std::collections::HashMap;

    pub type AsLock<K, V> = crate::sync::AsLock<HashMap<K, V>>;
    pub type AsLockWriteGuard<'w, K, V> = crate::sync::AsLockWriteGuard<'w, HashMap<K, V>>;
}

#[cfg(all(test, not(miri)))]
#[path = "hashmap_test.rs"]
mod test;
