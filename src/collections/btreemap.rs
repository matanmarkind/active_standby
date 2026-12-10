use std::collections::BTreeMap;

generate_collection! {
    <K, V> BTreeMap<K, V>;

    impl<K, V> AsLockWriteGuard<'_, K, V>
    where
        K: 'static + Ord + Clone + Send,
        V: 'static + Clone + Send,
    {
        crate::forward_to_tables! {
            pub fn insert(&mut self, key: K, value: V) -> Option<V>;
            pub fn clear(&mut self);
            pub fn retain(&mut self, f: impl 'static + Clone + Send + FnMut(&K, &mut V) -> bool);
        }

        pub fn remove<Q>(&mut self, key_like: Q) -> Option<V>
        where
            K: std::borrow::Borrow<Q>,
            Q: 'static + Ord + Send,
        {
            self.update_tables_closure(move |table| table.remove(&key_like))
        }

        pub fn remove_entry<Q>(&mut self, key_like: Q) -> Option<(K, V)>
        where
            K: std::borrow::Borrow<Q>,
            Q: 'static + Ord + Send,
        {
            self.update_tables_closure(move |table| table.remove_entry(&key_like))
        }

        pub fn append(&mut self, other: BTreeMap<K, V>) {
            self.update_tables_with(other, |table, mut other| table.append(&mut other));
        }
    }
}

#[cfg(test)]
#[path = "btreemap_test.rs"]
mod test;
