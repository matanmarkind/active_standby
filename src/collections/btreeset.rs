use std::collections::BTreeSet;

generate_collection! {
    <T> BTreeSet<T>;

    impl<T> AsLockWriteGuard<'_, T>
    where
        T: 'static + Ord + Clone + Send,
    {
        crate::forward_to_tables! {
            pub fn insert(&mut self, value: T) -> bool;
            pub fn replace(&mut self, value: T) -> Option<T>;
            pub fn clear(&mut self);
            pub fn retain(&mut self, f: impl 'static + Clone + Send + FnMut(&T) -> bool);
        }

        pub fn remove<Q>(&mut self, value_like: Q) -> bool
        where
            T: std::borrow::Borrow<Q>,
            Q: 'static + Ord + Send,
        {
            self.update_tables_closure(move |table| table.remove(&value_like))
        }

        pub fn take<Q>(&mut self, value_like: Q) -> Option<T>
        where
            T: std::borrow::Borrow<Q>,
            Q: 'static + Ord + Send,
        {
            self.update_tables_closure(move |table| table.take(&value_like))
        }

        pub fn append(&mut self, other: BTreeSet<T>) {
            self.update_tables_with(other, |table, mut other| table.append(&mut other));
        }
    }
}

#[cfg(test)]
#[path = "btreeset_test.rs"]
mod test;
