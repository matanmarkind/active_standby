use crate::UpdateTables;
use std::collections::HashMap;
use std::hash::Hash;

struct Drain {}

impl<'a, K, V> UpdateTables<'a, HashMap<K, V>, std::collections::hash_map::Drain<'a, K, V>>
    for Drain
where
    K: Eq + Hash,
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

generate_collection! {
    <K, V> HashMap<K, V>;

    impl<K, V> AsLockWriteGuard<'_, K, V>
    where
        K: 'static + Eq + Hash + Clone + Send,
        V: 'static + Clone + Send,
    {
        crate::forward_to_tables! {
            pub fn insert(&mut self, k: K, v: V) -> Option<V>;
            pub fn clear(&mut self);
            pub fn reserve(&mut self, additional: usize);
            pub fn shrink_to_fit(&mut self);
            pub fn retain(&mut self, f: impl 'static + Clone + Send + FnMut(&K, &mut V) -> bool);
        }

        pub fn remove<Q>(&mut self, key_like: Q) -> Option<V>
        where
            K: std::borrow::Borrow<Q>,
            Q: 'static + Hash + Eq + Send,
        {
            self.update_tables_closure(move |table| table.remove(&key_like))
        }

        pub fn remove_entry<Q>(&mut self, key_like: Q) -> Option<(K, V)>
        where
            K: std::borrow::Borrow<Q>,
            Q: 'static + Hash + Eq + Send,
        {
            self.update_tables_closure(move |table| table.remove_entry(&key_like))
        }

        pub fn drain(&mut self) -> std::collections::hash_map::Drain<'_, K, V> {
            self.update_tables(Drain {})
        }
    }
}

#[cfg(test)]
#[path = "hashmap_test.rs"]
mod test;
