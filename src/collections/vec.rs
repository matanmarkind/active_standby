use crate::UpdateTables;
// use std::collections::TryReserveError;
use std::ops::RangeBounds;

// Define the functions that the active_standby vector will have. Note that we
// only do this once, since both lockless & sync use the same UpdateTables
// trait.

struct Push<T> {
    value: T,
}

impl<'a, T> UpdateTables<'a, Vec<T>, ()> for Push<T>
where
    T: Clone,
{
    fn apply_first(&mut self, table: &'a mut Vec<T>) {
        table.push(self.value.clone());
    }
    fn apply_second(self, table: &mut Vec<T>) {
        table.push(self.value); // Move the value instead of cloning.
    }
}

struct Insert<T> {
    index: usize,
    element: T,
}

impl<'a, T> UpdateTables<'a, Vec<T>, ()> for Insert<T>
where
    T: Clone,
{
    fn apply_first(&mut self, table: &'a mut Vec<T>) {
        table.insert(self.index, self.element.clone());
    }
    fn apply_second(self, table: &mut Vec<T>) {
        // Move the value instead of cloning.
        table.insert(self.index, self.element);
    }
}

struct Append<T> {
    value: Vec<T>,
}

impl<'a, T> UpdateTables<'a, Vec<T>, ()> for Append<T>
where
    T: Clone,
{
    fn apply_first(&mut self, table: &'a mut Vec<T>) {
        table.append(&mut self.value.clone());
    }
    fn apply_second(mut self, table: &mut Vec<T>) {
        table.append(&mut self.value);
    }
}

struct ResizeWith<F> {
    new_len: usize,
    f: F,
}

impl<'a, T, F> UpdateTables<'a, Vec<T>, ()> for ResizeWith<F>
where
    F: Clone + FnMut() -> T,
{
    fn apply_first(&mut self, table: &'a mut Vec<T>) {
        table.resize_with(self.new_len, self.f.clone());
    }
    fn apply_second(self, table: &mut Vec<T>) {
        table.resize_with(self.new_len, self.f);
    }
}

struct ExtendFromWithin<R> {
    range: R,
}

impl<'a, T, R> UpdateTables<'a, Vec<T>, ()> for ExtendFromWithin<R>
where
    R: 'static + Clone + RangeBounds<usize>,
    T: Clone,
{
    fn apply_first(&mut self, table: &'a mut Vec<T>) {
        table.extend_from_within(self.range.clone());
    }
    fn apply_second(self, table: &mut Vec<T>) {
        table.extend_from_within(self.range);
    }
}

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

struct Retain<F> {
    f: F,
}

impl<'a, T, F> UpdateTables<'a, Vec<T>, ()> for Retain<F>
where
    F: 'static + Clone + FnMut(&T) -> bool,
{
    fn apply_first(&mut self, table: &'a mut Vec<T>) {
        table.retain(self.f.clone());
    }
    fn apply_second(self, table: &mut Vec<T>) {
        table.retain(self.f);
    }
}

struct DedupByKey<F> {
    f: F,
}

impl<'a, T, F, K> UpdateTables<'a, Vec<T>, ()> for DedupByKey<F>
where
    F: 'static + Clone + FnMut(&mut T) -> K,
    K: PartialEq<K>,
{
    fn apply_first(&mut self, table: &'a mut Vec<T>) {
        table.dedup_by_key(self.f.clone());
    }
    fn apply_second(self, table: &mut Vec<T>) {
        table.dedup_by_key(self.f);
    }
}

struct DedupBy<F> {
    f: F,
}

impl<'a, T, F> UpdateTables<'a, Vec<T>, ()> for DedupBy<F>
where
    F: 'static + Clone + FnMut(&mut T, &mut T) -> bool,
{
    fn apply_first(&mut self, table: &'a mut Vec<T>) {
        table.dedup_by(self.f.clone());
    }
    fn apply_second(self, table: &mut Vec<T>) {
        table.dedup_by(self.f);
    }
}

struct SortBy<F> {
    f: F,
}

impl<'a, T, F> UpdateTables<'a, Vec<T>, ()> for SortBy<F>
where
    F: Clone + FnMut(&T, &T) -> std::cmp::Ordering,
{
    fn apply_first(&mut self, table: &'a mut Vec<T>) {
        table.sort_by(self.f.clone());
    }
    fn apply_second(self, table: &mut Vec<T>) {
        table.sort_by(self.f);
    }
}

/// Implementation of Vec for use in the `active_standby` model.
/// `lockless::AsLockHandle<T>`, should function similarly to
/// `Arc<RwLock<Vec<T>>>`.
pub mod lockless {
    use super::*;
    crate::generate_lockless_aslockhandle!(Vec<T>);

    impl<T> AsLockWriteGuard<'_, T>
    where
        T: 'static + Clone + Send,
    {
        pub fn push(&mut self, value: T) {
            self.guard.update_tables(Push { value });
        }

        pub fn append(&mut self, other: &mut Vec<T>) {
            self.guard.update_tables(Append {
                value: std::mem::take(other),
            });
        }

        pub fn insert(&mut self, index: usize, element: T) {
            self.guard.update_tables(Insert { index, element });
        }
    }

    #[expect(
        clippy::redundant_closure_for_method_calls,
        reason = "`Vec::clear` etc. as fn items would need `T: 'static`, which these impls don't require"
    )]
    impl<T> AsLockWriteGuard<'_, T> {
        pub fn clear(&mut self) {
            self.guard.update_tables_closure(move |table| table.clear());
        }

        pub fn pop(&mut self) -> Option<T> {
            self.guard.update_tables_closure(move |table| table.pop())
        }

        pub fn reverse(&mut self) {
            self.guard
                .update_tables_closure(move |table| table.reverse());
        }

        pub fn reserve(&mut self, additional: usize) {
            self.guard
                .update_tables_closure(move |table| table.reserve(additional));
        }

        pub fn reserve_exact(&mut self, additional: usize) {
            self.guard
                .update_tables_closure(move |table| table.reserve_exact(additional));
        }

        // pub fn try_reserve(&mut self, additional: usize) -> Result<(), TryReserveError> {
        //     self.guard
        //         .update_tables_closure(move |table| table.try_reserve(additional))
        // }

        // pub fn try_reserve_exact(&mut self, additional: usize) -> Result<(), TryReserveError> {
        //     self.guard
        //         .update_tables_closure(move |table| table.try_reserve_exact(additional))
        // }

        pub fn shrink_to_fit(&mut self) {
            self.guard
                .update_tables_closure(move |table| table.shrink_to_fit());
        }

        pub fn shrink_to(&mut self, min_capacity: usize) {
            self.guard
                .update_tables_closure(move |table| table.shrink_to(min_capacity));
        }

        pub fn truncate(&mut self, len: usize) {
            self.guard
                .update_tables_closure(move |table| table.truncate(len));
        }

        pub fn swap_remove(&mut self, index: usize) -> T {
            self.guard
                .update_tables_closure(move |table| table.swap_remove(index))
        }

        pub fn remove(&mut self, index: usize) -> T {
            self.guard
                .update_tables_closure(move |table| table.remove(index))
        }

        pub fn extend_from_within<R>(&mut self, range: R)
        where
            R: 'static + Clone + Send + RangeBounds<usize>,
            T: Clone,
        {
            self.guard.update_tables(ExtendFromWithin { range });
        }

        pub fn retain<F>(&mut self, f: F)
        where
            F: 'static + Clone + Send + FnMut(&T) -> bool,
        {
            self.guard.update_tables(Retain { f });
        }

        pub fn resize_with<F>(&mut self, new_len: usize, f: F)
        where
            F: 'static + Clone + Send + FnMut() -> T,
        {
            self.guard.update_tables(ResizeWith { new_len, f });
        }

        pub fn dedup_by_key<F, K>(&mut self, f: F)
        where
            F: 'static + Clone + Send + FnMut(&mut T) -> K,
            K: 'static + PartialEq<K>, // Shouldn't need a lifetime.
        {
            self.guard.update_tables(DedupByKey { f });
        }

        pub fn dedup_by<F>(&mut self, f: F)
        where
            F: 'static + Clone + Send + FnMut(&mut T, &mut T) -> bool,
        {
            self.guard.update_tables(DedupBy { f });
        }

        pub fn sort_by<F>(&mut self, f: F)
        where
            F: 'static + Clone + Send + FnMut(&T, &T) -> std::cmp::Ordering,
        {
            self.guard.update_tables(SortBy { f });
        }
    }

    impl<T> AsLockWriteGuard<'_, T>
    where
        T: Ord,
    {
        pub fn sort(&mut self) {
            self.guard.update_tables_closure(move |table| table.sort());
        }

        pub fn sort_unstable(&mut self) {
            self.guard
                .update_tables_closure(move |table| table.sort_unstable());
        }
    }

    #[expect(
        clippy::redundant_closure_for_method_calls,
        reason = "`Vec::clear` etc. as fn items would need `T: 'static`, which these impls don't require"
    )]
    impl<T> AsLockWriteGuard<'_, T>
    where
        T: PartialEq<T>,
    {
        pub fn dedup(&mut self) {
            self.guard.update_tables_closure(|table| table.dedup());
        }
    }

    impl<'a, T> AsLockWriteGuard<'_, T> {
        pub fn drain<R>(&'a mut self, range: R) -> std::vec::Drain<'a, T>
        where
            R: 'static + Clone + Send + RangeBounds<usize>,
        {
            self.guard.update_tables(Drain { range })
        }
    }
}

/// Implementation of Vec for use in the `active_standby` model.
/// `sync::AsLock<T>`, should function similarly to `RwLock<Vec<T>>`.
pub mod sync {
    use super::*;
    crate::generate_sync_aslock!(Vec<T>);

    impl<T> AsLockWriteGuard<'_, T>
    where
        T: 'static + Clone + Send,
    {
        pub fn push(&mut self, value: T) {
            self.guard.update_tables(Push { value });
        }

        pub fn append(&mut self, other: &mut Vec<T>) {
            self.guard.update_tables(Append {
                value: std::mem::take(other),
            });
        }

        pub fn insert(&mut self, index: usize, element: T) {
            self.guard.update_tables(Insert { index, element });
        }
    }

    #[expect(
        clippy::redundant_closure_for_method_calls,
        reason = "`Vec::clear` etc. as fn items would need `T: 'static`, which these impls don't require"
    )]
    impl<T> AsLockWriteGuard<'_, T> {
        pub fn clear(&mut self) {
            self.guard.update_tables_closure(move |table| table.clear());
        }
        pub fn pop(&mut self) -> Option<T> {
            self.guard.update_tables_closure(move |table| table.pop())
        }

        pub fn reserve(&mut self, additional: usize) {
            self.guard
                .update_tables_closure(move |table| table.reserve(additional));
        }

        pub fn reserve_exact(&mut self, additional: usize) {
            self.guard
                .update_tables_closure(move |table| table.reserve_exact(additional));
        }

        // pub fn try_reserve(&mut self, additional: usize) -> Result<(), TryReserveError> {
        //     self.guard
        //         .update_tables_closure(move |table| table.try_reserve(additional))
        // }

        // pub fn try_reserve_exact(&mut self, additional: usize) -> Result<(), TryReserveError> {
        //     self.guard
        //         .update_tables_closure(move |table| table.try_reserve_exact(additional))
        // }

        pub fn shrink_to_fit(&mut self) {
            self.guard
                .update_tables_closure(move |table| table.shrink_to_fit());
        }

        pub fn shrink_to(&mut self, min_capacity: usize) {
            self.guard
                .update_tables_closure(move |table| table.shrink_to(min_capacity));
        }

        pub fn truncate(&mut self, len: usize) {
            self.guard
                .update_tables_closure(move |table| table.truncate(len));
        }

        pub fn swap_remove(&mut self, index: usize) -> T {
            self.guard
                .update_tables_closure(move |table| table.swap_remove(index))
        }

        pub fn remove(&mut self, index: usize) -> T {
            self.guard
                .update_tables_closure(move |table| table.remove(index))
        }

        pub fn extend_from_within<R>(&mut self, range: R)
        where
            R: 'static + Clone + Send + RangeBounds<usize>,
            T: Clone,
        {
            self.guard.update_tables(ExtendFromWithin { range });
        }

        pub fn retain<F>(&mut self, f: F)
        where
            F: 'static + Clone + Send + FnMut(&T) -> bool,
        {
            self.guard.update_tables(Retain { f });
        }

        pub fn resize_with<F>(&mut self, new_len: usize, f: F)
        where
            F: 'static + Clone + Send + FnMut() -> T,
        {
            self.guard.update_tables(ResizeWith { new_len, f });
        }

        pub fn dedup_by_key<F, K>(&mut self, f: F)
        where
            F: 'static + Clone + Send + FnMut(&mut T) -> K,
            K: 'static + PartialEq<K>, // Shouldn't need a lifetime.
        {
            self.guard.update_tables(DedupByKey { f });
        }

        pub fn dedup_by<F>(&mut self, f: F)
        where
            F: 'static + Clone + Send + FnMut(&mut T, &mut T) -> bool,
        {
            self.guard.update_tables(DedupBy { f });
        }

        pub fn sort_by<F>(&mut self, f: F)
        where
            F: 'static + Clone + Send + FnMut(&T, &T) -> std::cmp::Ordering,
        {
            self.guard.update_tables(SortBy { f });
        }
    }

    impl<T> AsLockWriteGuard<'_, T>
    where
        T: Ord,
    {
        pub fn sort(&mut self) {
            self.guard.update_tables_closure(move |table| table.sort());
        }

        pub fn sort_unstable(&mut self) {
            self.guard
                .update_tables_closure(move |table| table.sort_unstable());
        }
    }

    #[expect(
        clippy::redundant_closure_for_method_calls,
        reason = "`Vec::clear` etc. as fn items would need `T: 'static`, which these impls don't require"
    )]
    impl<T> AsLockWriteGuard<'_, T>
    where
        T: PartialEq<T>,
    {
        pub fn dedup(&mut self) {
            self.guard.update_tables_closure(|table| table.dedup());
        }
    }

    impl<'a, T> AsLockWriteGuard<'_, T> {
        pub fn drain<R>(&'a mut self, range: R) -> std::vec::Drain<'a, T>
        where
            R: 'static + Clone + Send + RangeBounds<usize>,
        {
            self.guard.update_tables(Drain { range })
        }
    }
}

#[cfg(test)]
#[path = "vec_test.rs"]
mod test;
