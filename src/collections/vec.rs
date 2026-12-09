use crate::UpdateTables;
use std::ops::RangeBounds;

struct Drain<R> {
    range: R,
}

impl<'a, T, R> UpdateTables<'a, Vec<T>, std::vec::Drain<'a, T>> for Drain<R>
where
    R: 'static + Clone + RangeBounds<usize>,
{
    fn apply_first(&mut self, table: &'a mut Vec<T>) -> std::vec::Drain<'a, T> {
        table.drain(self.range.clone())
    }
    fn apply_second(self, table: &mut Vec<T>) {
        table.drain(self.range);
    }
}

generate_collection! {
    <T> Vec<T>;

    impl<T> AsLockWriteGuard<'_, T>
    where
        T: 'static + Clone + Send,
    {
        crate::forward_to_tables! {
            pub fn push(&mut self, value: T);
            pub fn insert(&mut self, index: usize, element: T);
        }

        pub fn append(&mut self, other: &mut Vec<T>) {
            let other = std::mem::take(other);
            self.update_tables_with(other, |table, mut other| table.append(&mut other));
        }
    }

    impl<T> AsLockWriteGuard<'_, T> {
        crate::forward_to_tables! {
            pub fn clear(&mut self);
            pub fn pop(&mut self) -> Option<T>;
            pub fn reverse(&mut self);
            pub fn reserve(&mut self, additional: usize);
            pub fn reserve_exact(&mut self, additional: usize);
            pub fn shrink_to_fit(&mut self);
            pub fn shrink_to(&mut self, min_capacity: usize);
            pub fn truncate(&mut self, len: usize);
            pub fn swap_remove(&mut self, index: usize) -> T;
            pub fn remove(&mut self, index: usize) -> T;
            pub fn retain(&mut self, f: impl 'static + Clone + Send + FnMut(&T) -> bool);
            pub fn resize_with(
                &mut self,
                new_len: usize,
                f: impl 'static + Clone + Send + FnMut() -> T,
            );
            pub fn dedup_by(
                &mut self,
                same_bucket: impl 'static + Clone + Send + FnMut(&mut T, &mut T) -> bool,
            );
            pub fn sort_by(
                &mut self,
                compare: impl 'static + Clone + Send + FnMut(&T, &T) -> std::cmp::Ordering,
            );
        }

        #[expect(
            clippy::redundant_closure_for_method_calls,
            reason = "as a fn item, `Vec::dedup_by_key` would need `T` and `K` to be `'static`"
        )]
        pub fn dedup_by_key<K: PartialEq>(
            &mut self,
            key: impl 'static + Clone + Send + FnMut(&mut T) -> K,
        ) {
            self.update_tables_with(key, |table, key| table.dedup_by_key(key));
        }

        pub fn drain<R>(&mut self, range: R) -> std::vec::Drain<'_, T>
        where
            R: 'static + Clone + Send + RangeBounds<usize>,
        {
            self.update_tables(Drain { range })
        }
    }

    impl<T: Clone> AsLockWriteGuard<'_, T> {
        crate::forward_to_tables! {
            pub fn extend_from_within(
                &mut self,
                src: impl 'static + Clone + Send + RangeBounds<usize>,
            );
        }
    }

    impl<T: Ord> AsLockWriteGuard<'_, T> {
        crate::forward_to_tables! {
            pub fn sort(&mut self);
            pub fn sort_unstable(&mut self);
        }
    }

    impl<T: PartialEq> AsLockWriteGuard<'_, T> {
        crate::forward_to_tables! {
            pub fn dedup(&mut self);
        }
    }
}

#[cfg(test)]
#[path = "vec_test.rs"]
mod test;
