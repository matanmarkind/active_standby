use super::*;
use std::fmt::Debug;

/// Asserts that the two tables are identical as far as a reader could tell.
/// `BTreeMap`'s `==` compares the entries in sorted order, which is the order
/// readers iterate in, and a `BTreeMap` has no capacity, so `==` covers it all.
#[track_caller]
fn assert_identical<K: PartialEq + Debug, V: PartialEq + Debug>(
    standby: &BTreeMap<K, V>,
    active: &BTreeMap<K, V>,
) {
    assert_eq!(
        standby, active,
        "the two tables diverged (standby, then active)"
    );
}

mod unsync_test {
    use super::*;
    use maplit::*;

    /// Checks that both tables equal `expected`, and that they are identical
    /// to each other (see `assert_identical`).
    #[track_caller]
    fn assert_tables_eq<K: PartialEq + Debug, V: PartialEq + Debug>(
        table: &unsync::AsLockHandle<K, V>,
        expected: &BTreeMap<K, V>,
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
        let expected = btreemap! {
            "hello" => 1,
            "world" => 2,
        };

        let table = unsync::AsLockHandle::<&str, i32>::default();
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
        let table = unsync::AsLockHandle::<&str, i32>::default();
        {
            let mut wg = table.write();
            wg.insert("hello", 1);
            wg.insert("world", 2);
            wg.clear();
        }

        assert!(table.read().is_empty());
        assert!(table.write().is_empty());
        assert!(table.read().is_empty());
    }

    #[test]
    fn remove() {
        let expected = btreemap! {
            "hello" => 1,
        };

        let table = unsync::AsLockHandle::<&str, i32>::default();
        {
            let mut wg = table.write();
            wg.insert("hello", 1);
            wg.insert("world", 2);
            assert_eq!(wg.remove("world"), Some(2));
            assert_eq!(*wg, expected);
        }

        assert_tables_eq(&table, &expected);
    }

    #[test]
    fn remove_entry() {
        let expected = btreemap! {
            "hello" => 1,
        };

        let table = unsync::AsLockHandle::<&str, i32>::default();
        {
            let mut wg = table.write();
            wg.insert("hello", 1);
            wg.insert("world", 2);
            assert_eq!(wg.remove_entry("world"), Some(("world", 2)));
            assert_eq!(*wg, expected);
        }

        assert_tables_eq(&table, &expected);
    }

    #[test]
    fn append() {
        let expected = btreemap! {
            "hello" => 1,
            "world" => 2,
            "name's" => 3,
            "joe" => 4,
        };

        let table = unsync::AsLockHandle::<&str, i32>::default();
        {
            let map1 = btreemap! {
                "hello" => 1,
                "world" => 2,
            };
            let map2 = btreemap! {
                "name's" => 3,
                "joe" => 4,
            };
            let mut wg = table.write();
            wg.append(map1);
            wg.append(map2);
            assert_eq!(*wg, expected);
        }

        assert_tables_eq(&table, &expected);
    }

    #[test]
    fn retain() {
        let table = unsync::AsLockHandle::new(btreemap! {
            "hello" => 1,
            "world" => 2,
            "name's" => 3,
            "joe" => 4,
        });
        table.write().retain(|k, v| k == &"hello" || *v % 2 == 0);
        assert_tables_eq(
            &table,
            &btreemap! {
                "hello" => 1,
                "world" => 2,
                "joe" => 4,
            },
        );
    }

    #[test]
    fn debug_str() {
        let table = unsync::AsLockHandle::<i32, i32>::default();
        {
            table.write().insert(12, -1);
        }

        assert_eq!(
            format!("{table:?}"),
            "AsLockHandle { num_readers: 1, num_ops_to_replay: 1, standby_table: {}, active_table: {12: -1} }",
        );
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
    use std::sync::Arc;

    /// Checks that both tables equal `expected`, and that they are identical
    /// to each other (see `assert_identical`).
    #[track_caller]
    fn assert_tables_eq<K: PartialEq + Debug, V: PartialEq + Debug>(
        table: &sync::AsLock<K, V>,
        expected: &BTreeMap<K, V>,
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
        let expected = btreemap! {
            "hello" => 1,
            "world" => 2,
        };

        let table = Arc::new(sync::AsLock::<&str, i32>::default());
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
        let table = Arc::new(sync::AsLock::<&str, i32>::default());
        {
            let mut wg = table.write();
            wg.insert("hello", 1);
            wg.insert("world", 2);
            wg.clear();
        }

        assert!(table.read().is_empty());
        assert!(table.write().is_empty());
        assert!(table.read().is_empty());
    }

    #[test]
    fn remove() {
        let expected = btreemap! {
            "hello" => 1,
        };

        let table = Arc::new(sync::AsLock::<&str, i32>::default());
        {
            let mut wg = table.write();
            wg.insert("hello", 1);
            wg.insert("world", 2);
            assert_eq!(wg.remove("world"), Some(2));
            assert_eq!(*wg, expected);
        }

        assert_tables_eq(&table, &expected);
    }

    #[test]
    fn remove_entry() {
        let expected = btreemap! {
            "hello" => 1,
        };

        let table = Arc::new(sync::AsLock::<&str, i32>::default());
        {
            let mut wg = table.write();
            wg.insert("hello", 1);
            wg.insert("world", 2);
            assert_eq!(wg.remove_entry("world"), Some(("world", 2)));
            assert_eq!(*wg, expected);
        }

        assert_tables_eq(&table, &expected);
    }

    #[test]
    fn append() {
        let expected = btreemap! {
            "hello" => 1,
            "world" => 2,
            "name's" => 3,
            "joe" => 4,
        };

        let table = Arc::new(sync::AsLock::<&str, i32>::default());
        {
            let map1 = btreemap! {
                "hello" => 1,
                "world" => 2,
            };
            let map2 = btreemap! {
                "name's" => 3,
                "joe" => 4,
            };
            let mut wg = table.write();
            wg.append(map1);
            wg.append(map2);
            assert_eq!(*wg, expected);
        }

        assert_tables_eq(&table, &expected);
    }

    #[test]
    fn retain() {
        let table = sync::AsLock::new(btreemap! {
            "hello" => 1,
            "world" => 2,
            "name's" => 3,
            "joe" => 4,
        });
        table.write().retain(|k, v| k == &"hello" || *v % 2 == 0);
        assert_tables_eq(
            &table,
            &btreemap! {
                "hello" => 1,
                "world" => 2,
                "joe" => 4,
            },
        );
    }

    #[test]
    fn debug_str() {
        let table = Arc::new(sync::AsLock::<i32, i32>::default());
        {
            table.write().insert(12, -1);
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
