use super::*;
use std::fmt::Debug;

/// Asserts that the two tables are identical as far as a reader could tell:
/// the same elements in the same order (`Vec`'s `==` is ordered), and the same
/// capacity.
#[track_caller]
fn assert_identical<T: PartialEq + Debug>(standby: &Vec<T>, active: &Vec<T>) {
    assert_eq!(
        standby, active,
        "the two tables diverged (standby, then active)"
    );
    assert_eq!(
        standby.capacity(),
        active.capacity(),
        "the two tables' capacities diverged (standby, then active)"
    );
}

mod unsync_test {
    use super::*;

    /// Checks that both tables equal `expected`, and that they are identical
    /// to each other (see `assert_identical`).
    #[track_caller]
    fn assert_tables_eq<T: PartialEq + Debug>(table: &unsync::AsLockHandle<T>, expected: &[T]) {
        assert_eq!(*table.read(), expected);
        {
            // Taking the write guard replays the pending updates on the
            // standby table, while readers still see the active table, so the
            // two can be compared directly.
            let wg = table.write();
            assert_identical(&wg, &table.read());
        }
        // Dropping the write guard swapped the tables, so readers now see the
        // one it updated.
        assert_eq!(*table.read(), expected);
    }

    #[test]
    fn push() {
        let lock1 = unsync::AsLockHandle::<i32>::default();
        let lock2 = lock1.clone();
        assert_eq!(lock1.read().len(), 0);

        {
            let mut wg = lock1.write();
            wg.push(2);
            assert_eq!(wg.len(), 1);
            assert_eq!(lock2.read().len(), 0);
        }

        // When the write guard is dropped it publishes the changes to the readers.
        assert_tables_eq(&lock1, &[2]);
    }

    #[test]
    fn clear() {
        let aslock = unsync::AsLockHandle::<i32>::default();
        assert_eq!(aslock.read().len(), 0);

        {
            let aslock2 = aslock.clone();
            let mut wg = aslock.write();
            wg.push(2);
            assert_eq!(wg.len(), 1);
            assert_eq!(aslock2.read().len(), 0);
        }

        // When the write guard is dropped it publishes the changes to the readers.
        assert_tables_eq(&aslock, &[2]);

        aslock.write().clear();
        assert_tables_eq(&aslock, &[]);
    }

    #[test]
    fn pop() {
        let table = unsync::AsLockHandle::<i32>::default();
        {
            let mut wg = table.write();
            wg.push(2);
            wg.push(3);
            wg.pop();
            wg.push(4);
        }

        // When the write guard is dropped it publishes the changes to the readers.
        assert_tables_eq(&table, &[2, 4]);
    }

    #[test]
    fn append() {
        let table = unsync::AsLockHandle::<i32>::default();
        let mut other = vec![1, 2, 3];
        table.write().append(&mut other);
        assert_eq!(other, [] as [i32; 0]);
        assert_tables_eq(&table, &[1, 2, 3]);
    }

    #[test]
    fn indirect_type() {
        let table = unsync::AsLockHandle::<Box<i32>>::default();
        table.write().push(Box::new(2));
        assert_tables_eq(&table, &[Box::new(2)]);
    }

    #[test]
    fn reverse() {
        let table = unsync::AsLockHandle::new(vec![1, 2, 3]);
        table.write().reverse();
        assert_tables_eq(&table, &[3, 2, 1]);
    }

    #[test]
    fn reserve() {
        let table = unsync::AsLockHandle::<i32>::default();
        table.write().reserve(123);

        assert!(table.read().capacity() >= 123);
        assert!(table.write().capacity() >= 123);
        assert!(table.read().capacity() >= 123);
    }

    #[test]
    fn reserve_exact() {
        let table = unsync::AsLockHandle::<i32>::default();
        table.write().reserve_exact(123);

        assert_eq!(table.read().capacity(), 123);
        assert_eq!(table.write().capacity(), 123);
        assert_eq!(table.read().capacity(), 123);
    }

    // #[test]
    // fn try_reserve() {
    //     let table = unsync::AsLockHandle::<i32>::default();
    //     assert!(table.write().try_reserve(123).is_ok());

    //     assert!(table.read().capacity() >= 123);
    //     assert!(table.write().capacity() >= 123);
    //     assert!(table.read().capacity() >= 123);
    // }

    // #[test]
    // fn try_reserve_exact() {
    //     let table = unsync::AsLockHandle::<i32>::default();
    //     assert!(table.write().try_reserve_exact(123).is_ok());

    //     assert_eq!(table.read().capacity(), 123);
    //     assert_eq!(table.write().capacity(), 123);
    //     assert_eq!(table.read().capacity(), 123);
    // }

    #[test]
    fn shrink_to_fit() {
        let table = unsync::AsLockHandle::<i32>::default();

        {
            let mut wg = table.write();
            wg.reserve_exact(123);
            wg.push(2);
            wg.push(3);
            wg.shrink_to_fit();
        }

        assert_eq!(table.read().capacity(), 2);
        assert_eq!(table.write().capacity(), 2);
        assert_eq!(table.read().capacity(), 2);
    }

    #[test]
    fn shrink_to() {
        let table = unsync::AsLockHandle::<i32>::default();

        {
            let mut wg = table.write();
            wg.reserve_exact(123);
            wg.push(2);
            wg.push(3);
            wg.shrink_to(10);
        }

        assert_eq!(table.read().capacity(), 10);
        assert_eq!(table.write().capacity(), 10);
        assert_eq!(table.read().capacity(), 10);
    }

    #[test]
    fn truncate() {
        let table = unsync::AsLockHandle::<i32>::default();

        {
            let mut wg = table.write();
            for i in 0..10 {
                wg.push(i);
            }
            wg.truncate(3);
        }

        assert_tables_eq(&table, &[0, 1, 2]);
    }

    #[test]
    fn swap_remove() {
        let table = unsync::AsLockHandle::<i32>::default();

        {
            let mut wg = table.write();
            for i in 0..5 {
                wg.push(i);
            }
            assert_eq!(wg.swap_remove(2), 2);
        }

        assert_tables_eq(&table, &[0, 1, 4, 3]);
    }

    #[test]
    fn remove() {
        let table = unsync::AsLockHandle::<i32>::default();

        {
            let mut wg = table.write();
            for i in 0..5 {
                wg.push(i);
            }
            assert_eq!(wg.remove(2), 2);
        }

        assert_tables_eq(&table, &[0, 1, 3, 4]);
    }

    #[test]
    fn extend_from_within() {
        let table = unsync::AsLockHandle::<i32>::new(vec![1, 2, 3]);
        table.write().extend_from_within(1..);
        assert_tables_eq(&table, &[1, 2, 3, 2, 3]);
    }

    #[test]
    fn insert() {
        let table = unsync::AsLockHandle::<i32>::default();
        let table2 = table.clone();

        {
            let mut wg = table.write();
            for i in 0..5 {
                wg.push(i);
            }
            wg.insert(2, 10);
            assert_eq!(*wg, vec![0, 1, 10, 2, 3, 4]);
            assert_eq!(*table2.read(), vec![]);
        }

        assert_tables_eq(&table, &[0, 1, 10, 2, 3, 4]);
    }

    #[test]
    fn retain() {
        let table = unsync::AsLockHandle::<i32>::default();

        {
            let mut wg = table.write();
            for i in 0..5 {
                wg.push(i);
            }
            wg.retain(|element| element % 2 == 0);
        }

        assert_tables_eq(&table, &[0, 2, 4]);
    }

    #[test]
    fn resize_with() {
        let table = unsync::AsLockHandle::<i32>::new(vec![1, 2]);
        let mut i = 2;
        table.write().resize_with(4, move || {
            i += 1;
            i
        });
        assert_tables_eq(&table, &[1, 2, 3, 4]);
    }

    #[test]
    fn sort_by() {
        let table = unsync::AsLockHandle::new(vec![-5, 4, 1, -3, 2]);
        table.write().sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_tables_eq(&table, &[-5, -3, 1, 2, 4]);
    }

    #[test]
    fn sort() {
        let table = unsync::AsLockHandle::new(vec![-5, 4, 1, -3, 2]);
        table.write().sort();
        assert_tables_eq(&table, &[-5, -3, 1, 2, 4]);
    }

    #[test]
    fn sort_unstable() {
        let table = unsync::AsLockHandle::new(vec![-5, 4, 1, -3, 2]);
        table.write().sort_unstable();
        assert_tables_eq(&table, &[-5, -3, 1, 2, 4]);
    }

    #[test]
    fn dedup() {
        let table = unsync::AsLockHandle::<i32>::new(vec![1, 1, 2, 3, 3, 2]);
        table.write().dedup();
        assert_tables_eq(&table, &[1, 2, 3, 2]);
    }

    #[test]
    fn dedup_by_key() {
        let table = unsync::AsLockHandle::<i32>::new(vec![1, 1, 2, 3, 3, 2]);
        table.write().dedup_by_key(|a| *a);
        assert_tables_eq(&table, &[1, 2, 3, 2]);
    }

    #[test]
    fn dedup_by() {
        let table = unsync::AsLockHandle::<i32>::new(vec![1, 1, 2, 3, 3, 2]);
        table.write().dedup_by(|a, b| a == b);
        assert_tables_eq(&table, &[1, 2, 3, 2]);
    }

    #[test]
    fn drain() {
        let table = unsync::AsLockHandle::<i32>::new(vec![]);

        {
            let mut wg = table.write();
            for i in 0..5 {
                wg.push(i + 1);
            }
            assert_eq!(wg.drain(1..4).collect::<Vec<_>>(), vec![2, 3, 4]);
        }

        assert_tables_eq(&table, &[1, 5]);
    }

    #[test]
    fn lifetimes() {
        let table = unsync::AsLockHandle::<i32>::from_identical(vec![], vec![]);

        {
            let mut wg = table.write();
            for i in 0..5 {
                wg.push(i + 1);
            }
            // Switching the order of 'drain' and 'swapped' fails to compile due
            // to the borrow checker, since 'drain' is tied to the lifetime of
            // table.
            let swapped = wg.swap_remove(1);
            let drain = wg.drain(1..4);
            assert_eq!(drain.collect::<Vec<_>>(), vec![5, 3, 4]);
            assert_eq!(swapped, 2);
        }

        assert_tables_eq(&table, &[1]);
    }

    #[test]
    fn debug_str() {
        let table = super::unsync::AsLockHandle::<i32>::default();
        {
            table.write().push(12);
        }

        assert_eq!(format!("{table:?}"), "AsLockHandle { num_readers: 1, num_ops_to_replay: 1, standby_table: [], active_table: [12] }");
        assert_eq!(
            format!("{:?}", table.write()),
            "AsLockWriteGuard { num_readers: 1, ops_to_replay: 0, standby_table: [12] }",
        );
        assert_eq!(format!("{:?}", table.read()), "[12]");
    }

    #[test]
    fn update_tables_raw() {
        let table = super::unsync::AsLockHandle::<i32>::default();
        {
            table.write().update_tables(Push { value: 1 });
            table.write().update_tables(Push { value: 2 });
            table.write().update_tables_closure(|v| {
                for x in v.iter_mut() {
                    *x += 1;
                }
            });
        }
        assert_eq!(*table.read(), vec![2, 3]);
    }

    #[test]
    fn sort_by_panic_poisons() {
        // A common way to sort floats, which panics partway through the sort
        // when it reaches the NaN.
        let table = unsync::AsLockHandle::new(vec![3.0, f64::NAN, 1.0, 2.0]);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            table.write().sort_by(|a, b| a.partial_cmp(b).unwrap());
        }))
        .unwrap_err();

        // Readers keep the unsorted table (compared via Debug since NaN !=
        // NaN), and every later write panics.
        assert_eq!(format!("{:?}", *table.read()), "[3.0, NaN, 1.0, 2.0]");
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(table.write()))).unwrap_err();
    }
}

mod sync_test {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    /// Checks that both tables equal `expected`, and that they are identical
    /// to each other (see `assert_identical`).
    #[track_caller]
    fn assert_tables_eq<T: PartialEq + Debug>(table: &sync::AsLock<T>, expected: &[T]) {
        assert_eq!(*table.read(), expected);
        {
            // Taking the write guard replays the pending updates on the
            // standby table, while readers still see the active table, so the
            // two can be compared directly.
            let wg = table.write();
            assert_identical(&wg, &table.read());
        }
        // Dropping the write guard swapped the tables, so readers now see the
        // one it updated.
        assert_eq!(*table.read(), expected);
    }

    #[test]
    fn push() {
        let lock1 = Arc::new(sync::AsLock::<i32>::default());
        let lock2 = Arc::clone(&lock1);
        assert_eq!(lock1.read().len(), 0);

        {
            let mut wg = lock1.write();
            wg.push(2);
            assert_eq!(wg.len(), 1);
            {
                // Perform check in another thread to avoid potential deadlock
                // (calling both read and write on aslock at the same time).
                assert!(thread::spawn(move || {
                    assert_eq!(lock2.read().len(), 0);
                })
                .join()
                .is_ok());
            }
        }

        // When the write guard is dropped it publishes the changes to the readers.
        assert_tables_eq(&lock1, &[2]);
    }

    #[test]
    fn clear() {
        let table = Arc::new(sync::AsLock::<i32>::default());
        assert_eq!(table.read().len(), 0);

        {
            let mut wg = table.write();
            wg.push(2);
            assert_eq!(wg.len(), 1);
            {
                // Perform check in another thread to avoid potential deadlock
                // (calling both read and write on aslock at the same time).
                let table = Arc::clone(&table);
                assert!(thread::spawn(move || {
                    assert_eq!(table.read().len(), 0);
                })
                .join()
                .is_ok());
            }
        }

        // When the write guard is dropped it publishes the changes to the readers.
        assert_tables_eq(&table, &[2]);

        table.write().clear();
        assert_tables_eq(&table, &[]);
    }

    #[test]
    fn pop() {
        let table = Arc::new(sync::AsLock::<i32>::default());
        {
            let mut wg = table.write();
            wg.push(2);
            wg.push(3);
            wg.pop();
            wg.push(4);
        }

        // When the write guard is dropped it publishes the changes to the readers.
        assert_tables_eq(&table, &[2, 4]);
    }

    #[test]
    fn append() {
        let table = sync::AsLock::<i32>::default();
        let mut other = vec![1, 2, 3];
        table.write().append(&mut other);
        assert_eq!(other, [] as [i32; 0]);
        assert_tables_eq(&table, &[1, 2, 3]);
    }

    #[test]
    fn indirect_type() {
        let table = sync::AsLock::<Box<i32>>::default();
        table.write().push(Box::new(2));
        assert_tables_eq(&table, &[Box::new(2)]);
    }

    #[test]
    fn reserve() {
        let table = Arc::new(sync::AsLock::<i32>::default());
        table.write().reserve(123);

        assert!(table.read().capacity() >= 123);
        assert!(table.write().capacity() >= 123);
        assert!(table.read().capacity() >= 123);
    }

    #[test]
    fn reserve_exact() {
        let table = Arc::new(sync::AsLock::<i32>::default());
        table.write().reserve_exact(123);

        assert_eq!(table.read().capacity(), 123);
        assert_eq!(table.write().capacity(), 123);
        assert_eq!(table.read().capacity(), 123);
    }

    // #[test]
    // fn try_reserve() {
    //     let table = Arc::new(sync::AsLock::<i32>::default());
    //     assert!(table.write().try_reserve(123).is_ok());

    //     assert!(table.read().capacity() >= 123);
    //     assert!(table.write().capacity() >= 123);
    //     assert!(table.read().capacity() >= 123);
    // }

    // #[test]
    // fn try_reserve_exact() {
    //     let table = Arc::new(sync::AsLock::<i32>::default());
    //     assert!(table.write().try_reserve_exact(123).is_ok());

    //     assert_eq!(table.read().capacity(), 123);
    //     assert_eq!(table.write().capacity(), 123);
    //     assert_eq!(table.read().capacity(), 123);
    // }

    #[test]
    fn shrink_to_fit() {
        let table = Arc::new(sync::AsLock::<i32>::default());

        {
            let mut wg = table.write();
            wg.reserve_exact(123);
            wg.push(2);
            wg.push(3);
            wg.shrink_to_fit();
        }

        assert_eq!(table.read().capacity(), 2);
        assert_eq!(table.write().capacity(), 2);
        assert_eq!(table.read().capacity(), 2);
    }

    #[test]
    fn shrink_to() {
        let table = sync::AsLock::<i32>::default();

        {
            let mut wg = table.write();
            wg.reserve_exact(123);
            wg.push(2);
            wg.push(3);
            wg.shrink_to(10);
        }

        assert_eq!(table.read().capacity(), 10);
        assert_eq!(table.write().capacity(), 10);
        assert_eq!(table.read().capacity(), 10);
    }

    #[test]
    fn truncate() {
        let table = sync::AsLock::<i32>::new(vec![0, 1, 2, 3, 4]);
        table.write().truncate(3);
        assert_tables_eq(&table, &[0, 1, 2]);
    }

    #[test]
    fn swap_remove() {
        let table = sync::AsLock::<i32>::new(vec![0, 1, 2, 3, 4]);
        assert_eq!(table.write().swap_remove(2), 2);
        assert_tables_eq(&table, &[0, 1, 4, 3]);
    }

    #[test]
    fn remove() {
        let table = sync::AsLock::<i32>::new(vec![0, 1, 2, 3, 4]);
        assert_eq!(table.write().remove(2), 2);
        assert_tables_eq(&table, &[0, 1, 3, 4]);
    }

    #[test]
    fn extend_from_within() {
        let table = sync::AsLock::<i32>::new(vec![1, 2, 3]);
        table.write().extend_from_within(1..);
        assert_tables_eq(&table, &[1, 2, 3, 2, 3]);
    }

    #[test]
    fn insert() {
        let table = Arc::new(sync::AsLock::<i32>::default());

        {
            let mut wg = table.write();
            for i in 0..5 {
                wg.push(i);
            }
            wg.insert(2, 10);
            assert_eq!(*wg, vec![0, 1, 10, 2, 3, 4]);
            {
                // Perform check in another thread to avoid potential deadlock
                // (calling both read and write on aslock at the same time).
                let table = Arc::clone(&table);
                assert!(thread::spawn(move || {
                    assert_eq!(*table.read(), vec![]);
                })
                .join()
                .is_ok());
            }
        }

        assert_tables_eq(&table, &[0, 1, 10, 2, 3, 4]);
    }

    #[test]
    fn retain() {
        let table = sync::AsLock::<i32>::new(vec![0, 1, 2, 3, 4]);
        table.write().retain(|element| element % 2 == 0);
        assert_tables_eq(&table, &[0, 2, 4]);
    }

    #[test]
    fn resize_with() {
        let table = sync::AsLock::<i32>::new(vec![1, 2]);
        let mut i = 2;
        table.write().resize_with(4, move || {
            i += 1;
            i
        });
        assert_tables_eq(&table, &[1, 2, 3, 4]);
    }

    #[test]
    fn sort_by() {
        let table = sync::AsLock::new(vec![-5, 4, 1, -3, 2]);
        table.write().sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_tables_eq(&table, &[-5, -3, 1, 2, 4]);
    }

    #[test]
    fn sort() {
        let table = sync::AsLock::new(vec![-5, 4, 1, -3, 2]);
        table.write().sort();
        assert_tables_eq(&table, &[-5, -3, 1, 2, 4]);
    }

    #[test]
    fn sort_unstable() {
        let table = sync::AsLock::new(vec![-5, 4, 1, -3, 2]);
        table.write().sort_unstable();
        assert_tables_eq(&table, &[-5, -3, 1, 2, 4]);
    }

    #[test]
    fn dedup() {
        let table = sync::AsLock::<i32>::new(vec![1, 1, 2, 3, 3, 2]);
        table.write().dedup();
        assert_tables_eq(&table, &[1, 2, 3, 2]);
    }

    #[test]
    fn dedup_by_key() {
        let table = sync::AsLock::<i32>::new(vec![1, 1, 2, 3, 3, 2]);
        table.write().dedup_by_key(|a| *a);
        assert_tables_eq(&table, &[1, 2, 3, 2]);
    }

    #[test]
    fn dedup_by() {
        let table = sync::AsLock::<i32>::new(vec![1, 1, 2, 3, 3, 2]);
        table.write().dedup_by(|a, b| a == b);
        assert_tables_eq(&table, &[1, 2, 3, 2]);
    }

    #[test]
    fn drain() {
        let table = sync::AsLock::<i32>::new(vec![0, 1, 2, 3, 4]);
        assert_eq!(table.write().drain(1..4).collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_tables_eq(&table, &[0, 4]);
    }

    #[test]
    fn lifetimes() {
        let table = sync::AsLock::<i32>::from_identical(vec![], vec![]);

        {
            let mut wg = table.write();
            for i in 0..5 {
                wg.push(i + 1);
            }
            // Switching the order of 'drain' and 'swapped' fails to compile due
            // to the borrow checker, since 'drain' is tied to the lifetime of
            // table.
            let swapped = wg.swap_remove(1);
            let drain = wg.drain(1..4);
            assert_eq!(drain.collect::<Vec<_>>(), vec![5, 3, 4]);
            assert_eq!(swapped, 2);
        }

        assert_tables_eq(&table, &[1]);
    }

    #[test]
    fn debug_str() {
        let table = Arc::new(sync::AsLock::<i32>::default());
        table.write().push(12);

        assert_eq!(
            format!("{table:?}"),
            "AsLock { num_ops_to_replay: 1, standby_table: [12], active_table: [12] }",
        );
        assert_eq!(
            format!("{:?}", table.write()),
            "AsLockWriteGuard { num_ops_to_replay: 0, standby_table: [12] }",
        );
        assert_eq!(format!("{:?}", table.read()), "[12]");
    }

    #[test]
    fn update_tables_raw() {
        let table = Arc::new(sync::AsLock::<i32>::default());
        {
            table.write().update_tables(Push { value: 1 });
            table.write().update_tables(Push { value: 2 });
            table.write().update_tables_closure(|v| {
                for x in v.iter_mut() {
                    *x += 1;
                }
            });
        }
        assert_eq!(*table.read(), vec![2, 3]);
    }

    #[test]
    fn sort_by_panic_poisons() {
        // A common way to sort floats, which panics partway through the sort
        // when it reaches the NaN.
        let table = sync::AsLock::new(vec![3.0, f64::NAN, 1.0, 2.0]);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            table.write().sort_by(|a, b| a.partial_cmp(b).unwrap());
        }))
        .unwrap_err();

        // Readers keep the unsorted table (compared via Debug since NaN !=
        // NaN), and every later write panics.
        assert_eq!(format!("{:?}", *table.read()), "[3.0, NaN, 1.0, 2.0]");
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(table.write()))).unwrap_err();
    }
}
