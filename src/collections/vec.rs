use crate::{UpdateTables, WriteGuard};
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

/// `Vec`'s methods that update the table, for the write guards of
/// `sync::collections::AsVec` and `unsync::collections::AsVecHandle`.
#[expect(
    clippy::redundant_closure_for_method_calls,
    reason = "as fn items, `Vec`'s methods would need `T` to be `'static`"
)]
pub trait VecWriteGuardExt<T>: WriteGuard<Table = Vec<T>> {
    fn push(&mut self, value: T)
    where
        T: 'static + Clone + Send,
    {
        self.update_tables_with(value, Vec::push);
    }

    fn append(&mut self, other: &mut Vec<T>)
    where
        T: 'static + Clone + Send,
    {
        let other = std::mem::take(other);
        self.update_tables_with(other, |table, mut other| table.append(&mut other));
    }

    fn insert(&mut self, index: usize, element: T)
    where
        T: 'static + Clone + Send,
    {
        self.update_tables_with(element, move |table, element| {
            table.insert(index, element);
        });
    }

    fn clear(&mut self) {
        self.update_tables_closure(|table| table.clear());
    }

    fn pop(&mut self) -> Option<T> {
        self.update_tables_closure(|table| table.pop())
    }

    fn reverse(&mut self) {
        self.update_tables_closure(|table| table.reverse());
    }

    fn reserve(&mut self, additional: usize) {
        self.update_tables_closure(move |table| table.reserve(additional));
    }

    fn reserve_exact(&mut self, additional: usize) {
        self.update_tables_closure(move |table| table.reserve_exact(additional));
    }

    fn shrink_to_fit(&mut self) {
        self.update_tables_closure(|table| table.shrink_to_fit());
    }

    fn shrink_to(&mut self, min_capacity: usize) {
        self.update_tables_closure(move |table| table.shrink_to(min_capacity));
    }

    fn truncate(&mut self, len: usize) {
        self.update_tables_closure(move |table| table.truncate(len));
    }

    fn swap_remove(&mut self, index: usize) -> T {
        self.update_tables_closure(move |table| table.swap_remove(index))
    }

    fn remove(&mut self, index: usize) -> T {
        self.update_tables_closure(move |table| table.remove(index))
    }

    fn extend_from_within<R>(&mut self, range: R)
    where
        R: 'static + Clone + Send + RangeBounds<usize>,
        T: Clone,
    {
        self.update_tables_with(range, |table, range| table.extend_from_within(range));
    }

    fn retain<F>(&mut self, f: F)
    where
        F: 'static + Clone + Send + FnMut(&T) -> bool,
    {
        self.update_tables_with(f, |table, f| table.retain(f));
    }

    fn resize_with<F>(&mut self, new_len: usize, f: F)
    where
        F: 'static + Clone + Send + FnMut() -> T,
    {
        self.update_tables_with(f, move |table, f| table.resize_with(new_len, f));
    }

    fn dedup_by_key<F, K>(&mut self, f: F)
    where
        F: 'static + Clone + Send + FnMut(&mut T) -> K,
        K: PartialEq<K>,
    {
        self.update_tables_with(f, |table, f| table.dedup_by_key(f));
    }

    fn dedup_by<F>(&mut self, f: F)
    where
        F: 'static + Clone + Send + FnMut(&mut T, &mut T) -> bool,
    {
        self.update_tables_with(f, |table, f| table.dedup_by(f));
    }

    fn sort_by<F>(&mut self, f: F)
    where
        F: 'static + Clone + Send + FnMut(&T, &T) -> std::cmp::Ordering,
    {
        self.update_tables_with(f, |table, f| table.sort_by(f));
    }

    fn sort(&mut self)
    where
        T: Ord,
    {
        self.update_tables_closure(|table| table.sort());
    }

    fn sort_unstable(&mut self)
    where
        T: Ord,
    {
        self.update_tables_closure(|table| table.sort_unstable());
    }

    fn dedup(&mut self)
    where
        T: PartialEq<T>,
    {
        self.update_tables_closure(|table| table.dedup());
    }

    fn drain<R>(&mut self, range: R) -> std::vec::Drain<'_, T>
    where
        R: 'static + Clone + Send + RangeBounds<usize>,
    {
        self.update_tables(Drain { range })
    }
}

impl<T, G: WriteGuard<Table = Vec<T>>> VecWriteGuardExt<T> for G {}

pub mod unsync {
    pub type AsLockHandle<T> = crate::unsync::AsLockHandle<Vec<T>>;
    pub type AsLockWriteGuard<'w, T> = crate::unsync::AsLockWriteGuard<'w, Vec<T>>;
}

pub mod sync {
    pub type AsLock<T> = crate::sync::AsLock<Vec<T>>;
    pub type AsLockWriteGuard<'w, T> = crate::sync::AsLockWriteGuard<'w, Vec<T>>;
}

#[cfg(all(test, not(miri)))]
#[path = "vec_test.rs"]
mod test;
