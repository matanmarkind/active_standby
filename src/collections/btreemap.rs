use crate::WriteGuard;
use std::borrow::Borrow;
use std::collections::BTreeMap;

/// `BTreeMap`'s methods that update the table, for the write guards of
/// `sync::collections::AsBTreeMap` and `unsync::collections::AsBTreeMapHandle`.
#[expect(
    clippy::redundant_closure_for_method_calls,
    reason = "as fn items, `BTreeMap`'s methods would need `K` and `V` to be `'static`"
)]
pub trait BTreeMapWriteGuardExt<K, V>: WriteGuard<Table = BTreeMap<K, V>> {
    fn insert(&mut self, key: K, value: V) -> Option<V>
    where
        K: 'static + Ord + Clone + Send,
        V: 'static + Clone + Send,
    {
        self.update_tables_with((key, value), |table, (key, value)| table.insert(key, value))
    }

    fn clear(&mut self) {
        self.update_tables_closure(|table| table.clear());
    }

    fn remove<Q>(&mut self, key_like: Q) -> Option<V>
    where
        K: Ord + Borrow<Q>,
        Q: 'static + Ord + Send,
    {
        self.update_tables_closure(move |table| table.remove(&key_like))
    }

    fn remove_entry<Q>(&mut self, key_like: Q) -> Option<(K, V)>
    where
        K: Ord + Borrow<Q>,
        Q: 'static + Ord + Send,
    {
        self.update_tables_closure(move |table| table.remove_entry(&key_like))
    }

    fn append(&mut self, other: &mut BTreeMap<K, V>)
    where
        K: 'static + Ord + Clone + Send,
        V: 'static + Clone + Send,
    {
        let other = std::mem::take(other);
        self.update_tables_with(other, |table, mut other| table.append(&mut other));
    }

    fn retain<F>(&mut self, f: F)
    where
        K: Ord,
        F: 'static + Clone + Send + FnMut(&K, &mut V) -> bool,
    {
        self.update_tables_with(f, |table, f| table.retain(f));
    }
}

impl<K, V, G: WriteGuard<Table = BTreeMap<K, V>>> BTreeMapWriteGuardExt<K, V> for G {}

pub mod unsync {
    use std::collections::BTreeMap;

    pub type AsLockHandle<K, V> = crate::unsync::AsLockHandle<BTreeMap<K, V>>;
    pub type AsLockWriteGuard<'w, K, V> = crate::unsync::AsLockWriteGuard<'w, BTreeMap<K, V>>;
}

pub mod sync {
    use std::collections::BTreeMap;

    pub type AsLock<K, V> = crate::sync::AsLock<BTreeMap<K, V>>;
    pub type AsLockWriteGuard<'w, K, V> = crate::sync::AsLockWriteGuard<'w, BTreeMap<K, V>>;
}

#[cfg(all(test, not(miri)))]
#[path = "btreemap_test.rs"]
mod test;
