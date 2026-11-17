use super::*;
use std::fmt::Debug;
use std::hash::Hash;

/// Asserts that the two tables are identical as far as a reader could tell:
/// the same elements, iterated in the same order, and the same capacity.
/// `HashSet`'s `==` ignores order, so the elements are compared as lists in
/// iteration order. Tables with different hashers tend to iterate in
/// different orders, so this catches those too, though not on every run.
#[track_caller]
fn assert_identical<T: Eq + Hash + Debug>(standby: &HashSet<T>, active: &HashSet<T>) {
    assert_eq!(
        standby.iter().collect::<Vec<_>>(),
        active.iter().collect::<Vec<_>>(),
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
    use maplit::*;
    use more_asserts::*;

    /// Checks that both tables equal `expected`, and that they are identical
    /// to each other (see `assert_identical`).
    #[track_caller]
    fn assert_tables_eq<T: Eq + Hash + Debug>(
        table: &unsync::AsLockHandle<T>,
        expected: &HashSet<T>,
    ) {
        assert_eq!(*table.read(), *expected);
        {
            // Taking the write guard replays the pending updates on the
            // standby table, while readers still see the active table, so the
            // two can be compared directly.
            let wg = table.write();
            assert_identical(&wg, &table.read());
        }
        // Dropping the write guard swapped the tables, so readers now see the
        // one it updated.
        assert_eq!(*table.read(), *expected);
    }

    #[test]
    fn insert_and_replace() {
        let expected = hashset! {
            "hello",
            "world",
        };

        let table = unsync::AsLockHandle::new(expected.clone());
        table.write().replace("world");
        assert_tables_eq(&table, &expected);
    }

    #[test]
    fn clear() {
        let table = unsync::AsLockHandle::new(hashset! {
            "hello" ,
            "world",
        });
        table.write().clear();

        assert!(table.read().is_empty());
        assert!(table.write().is_empty());
        assert!(table.read().is_empty());
    }

    #[test]
    fn remove_and_take() {
        let expected = hashset! {
            "hello",
        };

        let table = unsync::AsLockHandle::<&str>::new(std::collections::HashSet::new());
        {
            let mut wg = table.write();
            wg.insert("hello");
            wg.insert("world");
            wg.insert("I");
            assert!(wg.remove("world"));
            assert_eq!(wg.take("I"), Some("I"));
            assert_eq!(wg.take("I"), None);
            assert_eq!(*wg, expected);
        }
        assert_tables_eq(&table, &expected);
    }

    #[test]
    fn shrink_to_fit_and_reserve() {
        let table = unsync::AsLockHandle::<&str>::new(std::collections::HashSet::new());
        let initial_capacity;
        let additional = 10;
        {
            let mut wg = table.write();
            wg.insert("hello");
            wg.insert("world");
            wg.shrink_to_fit();
            initial_capacity = wg.capacity();
            wg.reserve(additional);
            assert_ge!(wg.capacity(), initial_capacity + additional);
        }

        assert_ge!(table.read().capacity(), initial_capacity + additional);
        assert_ge!(table.write().capacity(), initial_capacity + additional);
        assert_ge!(table.read().capacity(), initial_capacity + additional);
        assert_tables_eq(
            &table,
            &hashset! {
                "hello",
                "world",
            },
        );
    }

    #[test]
    fn retain() {
        let table = unsync::AsLockHandle::new(hashset! {
            "hello",
            "world",
            "my",
            "name",
            "is",
            "joe",
        });
        table.write().retain(|&k| k.len() > 2);
        assert_tables_eq(
            &table,
            &hashset! {
                "joe",
                "world",
                "hello",
                "name",
            },
        );
    }

    #[test]
    fn drain() {
        let expected = hashset! {
            "hello" ,
            "world",
        };

        let table = unsync::AsLockHandle::new(expected.clone());
        assert_eq!(
            table
                .write()
                .drain()
                .collect::<std::collections::HashSet<_>>(),
            expected
        );

        assert!(table.read().is_empty());
        assert!(table.write().is_empty());
        assert!(table.read().is_empty());
    }

    #[test]
    fn debug_str() {
        let table = unsync::AsLockHandle::<i32>::default();
        table.write().insert(12);

        assert_eq!(format!("{table:?}"), "AsLockHandle { num_readers: 1, num_ops_to_replay: 1, standby_table: {}, active_table: {12} }");
        assert_eq!(
            format!("{:?}", table.write()),
            "AsLockWriteGuard { num_readers: 1, ops_to_replay: 0, standby_table: {12} }",
        );
        assert_eq!(format!("{:?}", table.read()), "{12}");
    }
}

mod sync_test {
    use super::*;
    use maplit::*;
    use more_asserts::*;
    use std::sync::Arc;

    /// Checks that both tables equal `expected`, and that they are identical
    /// to each other (see `assert_identical`).
    #[track_caller]
    fn assert_tables_eq<T: Eq + Hash + Debug>(table: &sync::AsLock<T>, expected: &HashSet<T>) {
        assert_eq!(*table.read(), *expected);
        {
            // Taking the write guard replays the pending updates on the
            // standby table, while readers still see the active table, so the
            // two can be compared directly.
            let wg = table.write();
            assert_identical(&wg, &table.read());
        }
        // Dropping the write guard swapped the tables, so readers now see the
        // one it updated.
        assert_eq!(*table.read(), *expected);
    }

    #[test]
    fn insert_and_replace() {
        let expected = hashset! {
            "hello",
            "world",
        };

        let table = sync::AsLock::new(expected.clone());
        table.write().replace("world");
        assert_tables_eq(&table, &expected);
    }

    #[test]
    fn clear() {
        let table = Arc::new(sync::AsLock::new(hashset! {
            "hello" ,
            "world",
        }));
        table.write().clear();

        assert!(table.read().is_empty());
        assert!(table.write().is_empty());
        assert!(table.read().is_empty());
    }

    #[test]
    fn remove_and_take() {
        let expected = hashset! {
            "hello",
        };

        let table = sync::AsLock::<&str>::new(std::collections::HashSet::new());
        {
            let mut wg = table.write();
            wg.insert("hello");
            wg.insert("world");
            wg.insert("I");
            assert!(wg.remove("world"));
            assert_eq!(wg.take("I"), Some("I"));
            assert_eq!(wg.take("I"), None);
            assert_eq!(*wg, expected);
        }
        assert_tables_eq(&table, &expected);
    }

    #[test]
    fn shrink_to_fit_and_reserve() {
        let table = sync::AsLock::<&str>::new(std::collections::HashSet::new());
        let initial_capacity;
        let additional = 10;
        {
            let mut wg = table.write();
            wg.insert("hello");
            wg.insert("world");
            wg.shrink_to_fit();
            initial_capacity = wg.capacity();
            wg.reserve(additional);
            assert_ge!(wg.capacity(), initial_capacity + additional);
        }

        assert_ge!(table.read().capacity(), initial_capacity + additional);
        assert_ge!(table.write().capacity(), initial_capacity + additional);
        assert_ge!(table.read().capacity(), initial_capacity + additional);
        assert_tables_eq(
            &table,
            &hashset! {
                "hello",
                "world",
            },
        );
    }

    #[test]
    fn retain() {
        let table = sync::AsLock::new(hashset! {
            "hello",
            "world",
            "my",
            "name",
            "is",
            "joe",
        });
        table.write().retain(|&k| k.len() > 2);
        assert_tables_eq(
            &table,
            &hashset! {
                "joe",
                "world",
                "hello",
                "name",
            },
        );
    }

    #[test]
    fn drain() {
        let expected = hashset! {
            "hello" ,
            "world",
        };

        let table = sync::AsLock::new(expected.clone());
        assert_eq!(
            table
                .write()
                .drain()
                .collect::<std::collections::HashSet<_>>(),
            expected
        );

        assert!(table.read().is_empty());
        assert!(table.write().is_empty());
        assert!(table.read().is_empty());
    }

    #[test]
    fn debug_str() {
        let table = sync::AsLock::<i32>::default();
        table.write().insert(12);

        assert_eq!(
            format!("{table:?}"),
            "AsLock { num_ops_to_replay: 1, standby_table: {12}, active_table: {12} }",
        );
        assert_eq!(
            format!("{:?}", table.write()),
            "AsLockWriteGuard { num_ops_to_replay: 0, standby_table: {12} }",
        );
        assert_eq!(format!("{:?}", table.read()), "{12}");
    }
}
