use super::*;
use std::fmt::Debug;

/// Asserts that the two tables are identical as far as a reader could tell.
/// `BTreeSet`'s `==` compares the elements in sorted order, which is the order
/// readers iterate in, and a `BTreeSet` has no capacity, so `==` covers it all.
#[track_caller]
fn assert_identical<T: PartialEq + Debug>(standby: &BTreeSet<T>, active: &BTreeSet<T>) {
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
    fn assert_tables_eq<T: PartialEq + Debug>(
        table: &unsync::AsLockHandle<T>,
        expected: &BTreeSet<T>,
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
        let expected = btreeset! {
            "hello",
            "world",
        };

        let table = unsync::AsLockHandle::<&str>::default();
        {
            let mut wg = table.write();
            wg.insert("hello");
            wg.insert("world");
            assert_eq!(*wg, expected);
        }
        assert_tables_eq(&table, &expected);
    }

    #[test]
    fn clear() {
        let table = unsync::AsLockHandle::<&str>::default();
        {
            let mut wg = table.write();
            wg.insert("hello");
            wg.insert("world");
            wg.clear();
        }

        assert!(table.read().is_empty());
        assert!(table.write().is_empty());
        assert!(table.read().is_empty());
    }

    #[test]
    fn remove_and_take() {
        let expected = btreeset! {
            "hello",
        };
        let table = unsync::AsLockHandle::<&str>::default();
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
    fn append() {
        let expected = btreeset! {
            "hello",
            "world",
            "name's",
            "joe",
        };

        let table = unsync::AsLockHandle::<&str>::default();
        {
            let map1 = btreeset! {
                "hello",
                "world",
            };
            let map2 = btreeset! {
                "name's" ,
                "joe" ,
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
        let table = unsync::AsLockHandle::new(btreeset! {
            "hello",
            "world",
            "name's",
            "joe",
        });
        table.write().retain(|t| t == &"hello");
        assert_tables_eq(
            &table,
            &btreeset! {
                "hello",
            },
        );
    }

    #[test]
    fn debug_str() {
        let table = unsync::AsLockHandle::<i32>::default();
        {
            table.write().insert(12);
        }

        assert_eq!(
            format!("{table:?}"),
            "AsLockHandle { num_readers: 1, num_ops_to_replay: 1, standby_table: {}, active_table: {12} }"
        );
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
    use std::sync::Arc;

    /// Checks that both tables equal `expected`, and that they are identical
    /// to each other (see `assert_identical`).
    #[track_caller]
    fn assert_tables_eq<T: PartialEq + Debug>(table: &sync::AsLock<T>, expected: &BTreeSet<T>) {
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
        let expected = btreeset! {
            "hello",
            "world",
        };

        let table = Arc::new(sync::AsLock::<&str>::default());
        {
            let mut wg = table.write();
            wg.insert("hello");
            wg.insert("world");
            assert_eq!(*wg, expected);
        }
        assert_tables_eq(&table, &expected);
    }

    #[test]
    fn clear() {
        let table = sync::AsLock::<&str>::default();
        {
            let mut wg = table.write();
            wg.insert("hello");
            wg.insert("world");
            wg.clear();
        }

        assert!(table.read().is_empty());
        assert!(table.write().is_empty());
        assert!(table.read().is_empty());
    }

    #[test]
    fn remove_and_take() {
        let expected = btreeset! {
            "hello",
        };
        let table = sync::AsLock::<&str>::default();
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
    fn append() {
        let expected = btreeset! {
            "hello",
            "world",
            "name's",
            "joe",
        };

        let table = sync::AsLock::<&str>::default();
        {
            let map1 = btreeset! {
                "hello",
                "world",
            };
            let map2 = btreeset! {
                "name's" ,
                "joe" ,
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
        let table = sync::AsLock::new(btreeset! {
            "hello",
            "world",
            "name's",
            "joe",
        });
        table.write().retain(|t| t == &"hello");
        assert_tables_eq(
            &table,
            &btreeset! {
                "hello",
            },
        );
    }

    #[test]
    fn debug_str() {
        let table = sync::AsLock::<i32>::default();
        {
            table.write().insert(12);
        }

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
