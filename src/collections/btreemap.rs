use crate::UpdateTables;
use std::collections::BTreeMap;

struct Insert<K, V> {
    key: K,
    value: V,
}

impl<'a, K, V> UpdateTables<'a, BTreeMap<K, V>, Option<V>> for Insert<K, V>
where
    K: Ord + Clone,
    V: Clone,
{
    fn apply_first(&mut self, table: &'a mut BTreeMap<K, V>) -> Option<V> {
        table.insert(self.key.clone(), self.value.clone())
    }
    fn apply_second(self, table: &mut BTreeMap<K, V>) {
        // Move the value instead of cloning.
        table.insert(self.key, self.value);
    }
}

struct Append<K, V> {
    other: BTreeMap<K, V>,
}

impl<'a, K, V> UpdateTables<'a, BTreeMap<K, V>, ()> for Append<K, V>
where
    K: Ord + Clone,
    V: Clone,
{
    fn apply_first(&mut self, table: &'a mut BTreeMap<K, V>) {
        for (k, v) in &self.other {
            table.insert(k.clone(), v.clone());
        }
    }
    fn apply_second(mut self, table: &mut BTreeMap<K, V>) {
        table.append(&mut self.other);
    }
}

struct Retain<F> {
    f: F,
}

impl<'a, K, V, F> UpdateTables<'a, BTreeMap<K, V>, ()> for Retain<F>
where
    K: Ord,
    V: Clone,
    F: Clone + FnMut(&K, &mut V) -> bool,
{
    fn apply_first(&mut self, table: &'a mut BTreeMap<K, V>) {
        table.retain(self.f.clone());
    }

    fn apply_second(self, table: &mut BTreeMap<K, V>) {
        table.retain(self.f);
    }
}

/// Implementation of `BtreeeMap` for use in the `active_standby` model.
/// `lockless::AsLockHandle<K, V>`, should function similarly to
/// `Arc<RwLock<BTreeMap<K, V>>>`.
pub mod lockless {
    use super::*;
    crate::generate_lockless_aslockhandle!(BTreeMap<K, V>);

    impl<K, V> AsLockWriteGuard<'_, K, V>
    where
        K: 'static + Ord + Clone + Send,
        V: 'static + Clone + Send,
    {
        pub fn insert(&mut self, key: K, value: V) -> Option<V> {
            self.guard.update_tables(Insert { key, value })
        }

        pub fn clear(&mut self) {
            self.guard.update_tables_closure(BTreeMap::clear);
        }

        pub fn remove<Q>(&mut self, key_like: Q) -> Option<V>
        where
            K: Ord + std::borrow::Borrow<Q>,
            Q: 'static + Ord + Send,
        {
            self.guard
                .update_tables_closure(move |table| table.remove(&key_like))
        }

        pub fn remove_entry<Q>(&mut self, key_like: Q) -> Option<(K, V)>
        where
            K: std::borrow::Borrow<Q>,
            Q: 'static + Ord + Send,
        {
            self.guard
                .update_tables_closure(move |table| table.remove_entry(&key_like))
        }

        pub fn append(&mut self, other: BTreeMap<K, V>) {
            self.guard.update_tables(Append { other });
        }

        pub fn retain<F>(&mut self, f: F)
        where
            F: 'static + Send + Clone + FnMut(&K, &mut V) -> bool,
        {
            self.guard.update_tables(Retain { f });
        }
    }
}

/// Implementation of `BtreeeMap` for use in the `active_standby` model.
/// `sync::AsLock<K, V>`, should function similarly to `RwLock<BTreeMap<K,
/// V>>`.
pub mod sync {
    use super::*;
    crate::generate_sync_aslock!(BTreeMap<K, V>);

    impl<K, V> AsLockWriteGuard<'_, K, V>
    where
        K: 'static + Ord + Clone + Send,
        V: 'static + Clone + Send,
    {
        pub fn insert(&mut self, key: K, value: V) -> Option<V> {
            self.guard.update_tables(Insert { key, value })
        }

        pub fn clear(&mut self) {
            self.guard.update_tables_closure(BTreeMap::clear);
        }

        pub fn remove<Q>(&mut self, key_like: Q) -> Option<V>
        where
            K: Ord + std::borrow::Borrow<Q>,
            Q: 'static + Ord + Send,
        {
            self.guard
                .update_tables_closure(move |table| table.remove(&key_like))
        }

        pub fn remove_entry<Q>(&mut self, key_like: Q) -> Option<(K, V)>
        where
            K: std::borrow::Borrow<Q>,
            Q: 'static + Ord + Send,
        {
            self.guard
                .update_tables_closure(move |table| table.remove_entry(&key_like))
        }

        pub fn append(&mut self, other: BTreeMap<K, V>) {
            self.guard.update_tables(Append { other });
        }

        pub fn retain<F>(&mut self, f: F)
        where
            F: 'static + Send + Clone + FnMut(&K, &mut V) -> bool,
        {
            self.guard.update_tables(Retain { f });
        }
    }
}

#[cfg(test)]
#[path = "btreemap_test.rs"]
mod test;
