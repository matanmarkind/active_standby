use super::*;
use std::fmt::Debug;
use std::hash::Hash;

/// Asserts that the two tables are identical as far as a reader could tell:
/// the same entries, iterated in the same order, and the same capacity.
/// `HashMap`'s `==` ignores order, so the entries are compared as lists in
/// iteration order. Tables with different hashers tend to iterate in
/// different orders, so this catches those too, though not on every run.
#[track_caller]
fn assert_identical<K: Eq + Hash + Debug, V: PartialEq + Debug>(
    standby: &HashMap<K, V>,
    active: &HashMap<K, V>,
) {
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
    fn assert_tables_eq<K: Eq + Hash + Debug, V: PartialEq + Debug>(
        table: &unsync::AsLockHandle<K, V>,
        expected: &HashMap<K, V>,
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
    fn insert() {
        let expected = hashmap! {
            "hello" => 1,
            "world" => 2,
        };

        let table = unsync::AsLockHandle::default();
        {
            let mut wg = table.write();
            wg.insert("hello", 1);
            wg.insert("world", 2);
            assert_eq!(*wg, expected);
        }
        assert_tables_eq(&table, &expected);
    }

    #[test]
    fn clear() {
        let table = unsync::AsLockHandle::new(hashmap! {
            "hello" => 1,
            "world" => 2,
        });
        table.write().clear();

        assert!(table.read().is_empty());
        assert!(table.write().is_empty());
        assert!(table.read().is_empty());
    }

    #[test]
    fn remove() {
        let table = unsync::AsLockHandle::new(hashmap! {
            "hello" => 1,
            "world"=> 2,
        });
        assert_eq!(table.write().remove("world"), Some(2));
        assert_tables_eq(
            &table,
            &hashmap! {
                "hello" => 1,
            },
        );
    }

    #[test]
    fn remove_entry() {
        let table = unsync::AsLockHandle::new(hashmap! {
            "hello" => 1,
            "world"=> 2,
        });
        assert_eq!(table.write().remove_entry("world"), Some(("world", 2)));
        assert_tables_eq(
            &table,
            &hashmap! {
                "hello" => 1,
            },
        );
    }

    #[test]
    fn shrink_to_fit_and_reserve() {
        let table = unsync::AsLockHandle::new(hashmap! {
            "hello" => 1,
            "world"=> 2,
        });
        let initial_capacity;
        let additional = 10;
        {
            let mut wg = table.write();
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
            &hashmap! {
                "hello" => 1,
                "world" => 2,
            },
        );
    }

    #[test]
    fn retain() {
        let expected = hashmap! {
            "joe" => -16,
            "world" => 0,
            "my" => 2
        };
        let table = unsync::AsLockHandle::default();
        {
            let mut wg = table.write();
            wg.insert("hello", 1);
            wg.insert("world", 0);
            wg.insert("my", 2);
            wg.insert("name", -1);
            wg.insert("is", 123);
            wg.insert("joe", -16);
            wg.retain(|_, &mut v| v % 2 == 0);
            assert_eq!(*wg, expected);
        }
        assert_tables_eq(&table, &expected);
    }

    #[test]
    fn drain() {
        let expected = hashmap! {
            "hello" => 1,
            "world" => 1,
        };

        let table = unsync::AsLockHandle::new(expected.clone());
        assert_eq!(
            table
                .write()
                .drain()
                .collect::<std::collections::HashMap<_, _>>(),
            expected
        );

        assert!(table.read().is_empty());
        assert!(table.write().is_empty());
        assert!(table.read().is_empty());
    }

    #[test]
    fn debug_str() {
        let table = unsync::AsLockHandle::default();
        {
            let mut wg = table.write();
            wg.insert(12, -1);
        }

        assert_eq!(format!("{table:?}"), "AsLockHandle { num_readers: 1, num_ops_to_replay: 1, standby_table: {}, active_table: {12: -1} }");
        assert_eq!(
            format!("{:?}", table.write()),
            "AsLockWriteGuard { num_readers: 1, ops_to_replay: 0, standby_table: {12: -1} }",
        );
        assert_eq!(format!("{:?}", table.read()), "{12: -1}");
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
    fn assert_tables_eq<K: Eq + Hash + Debug, V: PartialEq + Debug>(
        table: &sync::AsLock<K, V>,
        expected: &HashMap<K, V>,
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
    fn insert() {
        let expected = hashmap! {
            "hello" => 1,
            "world" => 2,
        };

        let table = Arc::new(sync::AsLock::default());
        {
            let mut wg = table.write();
            wg.insert("hello", 1);
            wg.insert("world", 2);
            assert_eq!(*wg, expected);
        }
        assert_tables_eq(&table, &expected);
    }

    #[test]
    fn clear() {
        let table = Arc::new(sync::AsLock::new(hashmap! {
            "hello" => 1,
            "world" => 2,
        }));
        table.write().clear();

        assert!(table.read().is_empty());
        assert!(table.write().is_empty());
        assert!(table.read().is_empty());
    }

    #[test]
    fn remove() {
        let table = sync::AsLock::new(hashmap! {
            "hello" => 1,
            "world"=> 2,
        });
        assert_eq!(table.write().remove("world"), Some(2));
        assert_tables_eq(
            &table,
            &hashmap! {
                "hello" => 1,
            },
        );
    }

    #[test]
    fn remove_entry() {
        let table = sync::AsLock::new(hashmap! {
            "hello" => 1,
            "world"=> 2,
        });
        assert_eq!(table.write().remove_entry("world"), Some(("world", 2)));
        assert_tables_eq(
            &table,
            &hashmap! {
                "hello" => 1,
            },
        );
    }

    #[test]
    fn shrink_to_fit_and_reserve() {
        let table = sync::AsLock::new(hashmap! {
            "hello" => 1,
            "world"=> 2,
        });
        let initial_capacity;
        let additional = 10;
        {
            let mut wg = table.write();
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
            &hashmap! {
                "hello" => 1,
                "world" => 2,
            },
        );
    }

    #[test]
    fn retain() {
        let expected = hashmap! {
            "joe" => -16,
            "world" => 0,
            "my" => 2
        };
        let table = sync::AsLock::default();
        {
            let mut wg = table.write();
            wg.insert("hello", 1);
            wg.insert("world", 0);
            wg.insert("my", 2);
            wg.insert("name", -1);
            wg.insert("is", 123);
            wg.insert("joe", -16);
            wg.retain(|_, &mut v| v % 2 == 0);
            assert_eq!(*wg, expected);
        }
        assert_tables_eq(&table, &expected);
    }

    #[test]
    fn drain() {
        let expected = hashmap! {
            "hello" => 1,
            "world" => 1,
        };

        let table = sync::AsLock::new(expected.clone());
        assert_eq!(
            table
                .write()
                .drain()
                .collect::<std::collections::HashMap<_, _>>(),
            expected
        );

        assert!(table.read().is_empty());
        assert!(table.write().is_empty());
        assert!(table.read().is_empty());
    }

    #[test]
    fn debug_str() {
        let table = sync::AsLock::default();
        {
            let mut wg = table.write();
            wg.insert(12, -1);
        }

        assert_eq!(
            format!("{table:?}"),
            "AsLock { num_ops_to_replay: 1, standby_table: {12: -1}, active_table: {12: -1} }",
        );
        assert_eq!(
            format!("{:?}", table.write()),
            "AsLockWriteGuard { num_ops_to_replay: 0, standby_table: {12: -1} }",
        );
        assert_eq!(format!("{:?}", table.read()), "{12: -1}");
    }
}
