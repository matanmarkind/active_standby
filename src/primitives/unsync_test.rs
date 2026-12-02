use super::*;
use std::thread;

struct PushVec<T> {
    value: T,
}
impl<'a, T> UpdateTables<'a, Vec<T>, ()> for PushVec<T>
where
    T: Clone + std::fmt::Debug,
{
    fn apply_first(&mut self, table: &'a mut Vec<T>) {
        dbg!(&table);
        table.push(self.value.clone());
        dbg!(&table);
    }
    fn apply_second(self, table: &mut Vec<T>) {
        table.push(self.value); // Move the value instead of cloning.
    }
}

struct PopVec {}
impl PopVec {
    fn apply<T>(table: &mut Vec<T>) -> Option<T> {
        table.pop()
    }
}
impl<'a, T> UpdateTables<'a, Vec<T>, Option<T>> for PopVec {
    fn apply_first(&mut self, table: &'a mut Vec<T>) -> Option<T> {
        Self::apply(table)
    }
    fn apply_second(self, table: &mut Vec<T>) {
        Self::apply(table);
    }
}

/// This is an example of what not to do!
struct MutableRef {}
impl<'a, T> UpdateTables<'a, Vec<T>, &'a mut T> for MutableRef {
    fn apply_first(&mut self, table: &'a mut Vec<T>) -> &'a mut T {
        &mut table[0]
    }
    fn apply_second(self, table: &mut Vec<T>) {
        let _ = &mut table[0];
    }
}

#[test]
#[should_panic(expected = "Reader is not reentrant")]
fn reader_not_reentrant() {
    let table = AsLockHandle::<Vec<i32>>::default();
    let _rg1 = table.read();
    let _rg2 = table.read();
}

#[test]
fn reentry_under_write_guard_panics() {
    let table = AsLockHandle::<Vec<i32>>::default();
    let other = table.clone();
    let _wg = table.write();
    assert_eq!(panic_message(|| drop(table.write())), REENTRANT);
    assert_eq!(panic_message(|| drop(other.write())), REENTRANT);
    assert_eq!(panic_message(|| drop(other.clone())), REENTRANT);
    assert_eq!(panic_message(|| drop(format!("{other:?}"))), REENTRANT);
}

#[test]
#[cfg(debug_assertions)]
fn write_under_stale_read_guard_panics() {
    let table = AsLockHandle::<i32>::default();
    let other = table.clone();
    let _rg = table.read();
    // Swaps the tables, leaving `_rg` on the standby table.
    drop(other.write());
    assert_eq!(panic_message(|| drop(table.write())), STALE_READ_GUARD);
    assert_eq!(panic_message(|| drop(other.write())), STALE_READ_GUARD);
}

#[test]
#[cfg(debug_assertions)]
fn waiting_for_a_write_that_waits_on_this_thread_panics() {
    let table = AsLockHandle::<i32>::default();
    let writer = table.clone();
    let rg = table.read();
    // Swaps the tables, leaving `rg` on the standby table.
    drop(table.write());
    thread::scope(|s| {
        s.spawn(move || drop(writer.write()));
        while !table.reader.readers.lock().writer_waiting {
            thread::yield_now();
        }
        assert_eq!(panic_message(|| drop(table.clone())), STALE_READ_GUARD);
        drop(rg);
    });
}

#[test]
fn publish_update() {
    let table = AsLockHandle::<Vec<i32>>::new(vec![]);
    assert_eq!(table.read().len(), 0);

    {
        let mut wg = table.write();
        wg.update_tables(PushVec { value: 2 });
        assert_eq!(wg.len(), 1);
        assert_eq!(table.read().len(), 0);
    }

    // When the write guard is dropped it publishes the changes to the readers.
    assert_eq!(*table.read(), vec![2]);
}

#[test]
fn update_tables_closure() {
    let table = AsLockHandle::<Vec<i32>>::default();
    assert_eq!(table.read().len(), 0);

    {
        let mut wg = table.write();
        wg.update_tables_closure(|vec| vec.push(2));
        assert_eq!(wg.len(), 1);
        assert_eq!(table.read().len(), 0);
    }

    // When the write guard is dropped it publishes the changes to the readers.
    assert_eq!(*table.read(), vec![2]);
}

#[test]
fn multi_apply() {
    let table = AsLockHandle::<Vec<i32>>::default();
    {
        let mut wg = table.write();
        wg.update_tables(PushVec { value: 2 });
        wg.update_tables(PushVec { value: 3 });
        wg.update_tables(PushVec { value: 4 });
        wg.update_tables(PopVec {});
        wg.update_tables(PushVec { value: 5 });
    }
    assert_eq!(*table.read(), vec![2, 3, 5]);
}

#[test]
fn multi_publish() {
    let table = AsLockHandle::<Vec<Box<i32>>>::default();
    {
        let mut wg = table.write();
        wg.update_tables(PushVec { value: Box::new(2) });
        wg.update_tables(PushVec { value: Box::new(3) });
        wg.update_tables(PopVec {});
        wg.update_tables(PushVec { value: Box::new(5) });
    }
    assert_eq!(*table.read(), vec![Box::new(2), Box::new(5)]);

    {
        let mut wg = table.write();
        wg.update_tables(PushVec { value: Box::new(9) });
        wg.update_tables(PushVec { value: Box::new(8) });
        wg.update_tables(PopVec {});
        wg.update_tables(PushVec { value: Box::new(7) });
    }
    assert_eq!(
        *table.read(),
        vec![Box::new(2), Box::new(5), Box::new(9), Box::new(7)]
    );

    table.write().update_tables(PopVec {});
    assert_eq!(*table.read(), vec![Box::new(2), Box::new(5), Box::new(9)]);
}

#[test]
fn multi_thread() {
    let table = AsLockHandle::<Vec<i32>>::default();
    let handler = {
        let table = table.clone();
        thread::spawn(move || {
            while *table.read() != vec![2, 3, 5] {
                // Since commits oly happen when an AsLockWriteGuard is dropped no reader
                // will see this state.
                assert_ne!(*table.read(), vec![2, 3, 4]);
            }

            // Show multiple readers in multiple threads.
            let handler = {
                let table = table;
                thread::spawn(move || while *table.read() != vec![2, 3, 5] {})
            };
            assert!(handler.join().is_ok());
        })
    };

    {
        let mut wg = table.write();
        wg.update_tables(PushVec { value: 2 });
        wg.update_tables(PushVec { value: 3 });
        wg.update_tables(PushVec { value: 4 });
        wg.update_tables(PopVec {});
        wg.update_tables(PushVec { value: 5 });
    }

    assert!(handler.join().is_ok());
}

#[test]
fn writer_dropped() {
    // Show that when the Writer is dropped, Readers remain valid.
    let table;
    {
        table = AsLockHandle::<Vec<i32>>::default();

        {
            let mut wg = table.write();
            wg.update_tables(PushVec { value: 2 });
            wg.update_tables(PushVec { value: 3 });
            wg.update_tables(PushVec { value: 4 });
            wg.update_tables(PopVec {});
            wg.update_tables(PushVec { value: 5 });
        }
    }
    assert_eq!(*table.read(), vec![2, 3, 5]);
}

#[test]
fn mutable_ref() {
    let table = AsLockHandle::<Vec<i32>>::default();

    {
        // Show that without giving a mutable interface we can still mutate
        // the underlying values in the table which will cause them to lose
        // consistency.
        let mut wg = table.write();
        wg.update_tables(PushVec { value: 2 });
        let mr = wg.update_tables(MutableRef {});
        *mr = 10;
    }

    assert_eq!(*table.read(), vec![10]);

    // This is bad and something clients must avoid. See comment on
    // UpdateTables trait for why this cannot be enforced by the library.
    assert_ne!(*table.read(), *table.write());
}

#[test]
fn debug_str() {
    let table = AsLockHandle::<Vec<i32>>::default();
    assert_eq!(
        format!("{table:?}"),
        "AsLockHandle { num_readers: 1, num_ops_to_replay: 0, standby_table: [], active_table: [] }"
    );

    {
        let mut wg = table.write();
        wg.update_tables(PushVec { value: 2 });
        assert_eq!(
            format!("{wg:?}"),
            "AsLockWriteGuard { num_readers: 1, ops_to_replay: 1, standby_table: [2] }"
        );
    }

    // No second AsLockWriteGuard has been created, so we have yet to replay the
    // ops on the standby_table.
    assert_eq!(
        format!("{table:?}"),
        "AsLockHandle { num_readers: 1, num_ops_to_replay: 1, standby_table: [], active_table: [2] }"
    );
    assert_eq!(format!("{:?}", table.read()), "[2]");
}

/// Runs `f`, which must panic, and returns the panic's message.
fn panic_message(f: impl FnOnce()) -> String {
    let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_err();
    match err.downcast::<String>() {
        Ok(msg) => *msg,
        Err(err) => (*err.downcast::<&str>().unwrap()).to_string(),
    }
}

/// Checks that both tables equal `expected`, and that they are identical to
/// each other: the same elements in the same order, and the same capacity.
#[track_caller]
fn assert_tables_eq<T: PartialEq + std::fmt::Debug>(aslock: &AsLockHandle<Vec<T>>, expected: &[T]) {
    assert_eq!(*aslock.read(), expected);
    {
        // Taking the write guard replays the pending updates on the standby
        // table, while readers still see the active table, so the two can be
        // compared directly. The read guard is dropped first, before the swap.
        let wg = aslock.write();
        let rg = aslock.read();
        assert_eq!(*wg, *rg, "the two tables diverged (standby, then active)");
        assert_eq!(
            wg.capacity(),
            rg.capacity(),
            "the two tables' capacities diverged (standby, then active)"
        );
    }
    // Dropping the write guard swapped the tables, so readers now see the one
    // it updated.
    assert_eq!(*aslock.read(), expected);
}

#[test]
fn panic_in_update_poisons() {
    let aslock = AsLockHandle::new(vec![1]);
    aslock.write().update_tables(PushVec { value: 2 });

    // The guard's first update completes, and the second panics partway,
    // after changing the table.
    let msg = panic_message(|| {
        let mut wg = aslock.write();
        wg.update_tables(PushVec { value: 3 });
        wg.update_tables_closure(|table| {
            table.push(4);
            panic!("partway");
        });
    });
    assert_eq!(msg, "partway");

    // Neither of the guard's updates is published, and readers are
    // unaffected.
    assert_eq!(*aslock.read(), vec![1, 2]);
    assert_eq!(
        format!("{aslock:?}"),
        "AsLockHandle { num_readers: 1, num_ops_to_replay: 1, poisoned: true, standby_table: [1, 2, 3, 4], active_table: [1, 2] }"
    );

    // Every later write panics.
    assert!(panic_message(|| drop(aslock.write())).contains("poisoned"));
    assert!(panic_message(|| drop(aslock.write())).contains("poisoned"));
    assert_eq!(*aslock.read(), vec![1, 2]);
}

#[test]
fn panic_outside_update_does_not_poison() {
    let aslock = AsLockHandle::new(vec![1]);
    let msg = panic_message(|| {
        let mut wg = aslock.write();
        wg.update_tables(PushVec { value: 2 });
        panic!("after the update");
    });
    assert_eq!(msg, "after the update");

    // The guard's update is published as usual, and the lock still works.
    assert_tables_eq(&aslock, &[1, 2]);
    aslock.write().update_tables(PushVec { value: 3 });
    assert_tables_eq(&aslock, &[1, 2, 3]);
}

#[test]
fn panic_in_replay_poisons() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let aslock = AsLockHandle::new(vec![1]);
    // Breaks the `UpdateTables` contract: it panics only on its second
    // application, when it is replayed on the other table.
    let calls = AtomicUsize::new(0);
    aslock.write().update_tables_closure(move |table| {
        assert_eq!(calls.fetch_add(1, Ordering::Relaxed), 0, "replayed");
        table.push(2);
    });
    assert_eq!(*aslock.read(), vec![1, 2]);

    // The replay panics in `write`, which poisons the lock. Readers keep the
    // active table, which was fully updated.
    assert!(panic_message(|| drop(aslock.write())).contains("replayed"));
    assert_eq!(*aslock.read(), vec![1, 2]);
    assert!(panic_message(|| drop(aslock.write())).contains("poisoned"));
}

#[test]
fn panic_caught_within_guard_stays_poisoned() {
    let aslock = AsLockHandle::new(vec![1]);
    {
        let mut wg = aslock.write();
        // The caller catches the panic and keeps using the guard. Its next
        // update must not clear the poison, or dropping the guard would
        // publish the half-updated table.
        panic_message(|| {
            wg.update_tables_closure(|table| {
                table.push(2);
                panic!("partway");
            });
        });
        assert!(panic_message(|| wg.update_tables(PushVec { value: 3 })).contains("poisoned"));
    }

    assert_eq!(*aslock.read(), vec![1]);
    assert!(panic_message(|| drop(aslock.write())).contains("poisoned"));
}

// A dropped reader's id must not be given to a new reader. The writer still
// waits on the id of a reader whose guard outlived the last swap, and would
// then wait on the new reader, which starts at epoch 0 and may never read.
#[test]
fn write_ignores_new_reader_after_waited_on_reader_is_dropped() {
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let aslock = AsLockHandle::new(0);
        let waited_on = aslock.clone();
        let rg = waited_on.read();
        // Swaps the tables, leaving `rg` on the standby table.
        drop(aslock.write());
        drop(rg);
        drop(waited_on);
        // Never reads.
        let _new_reader = aslock.clone();

        drop(aslock.write());
        done_tx.send(()).unwrap();
    });
    assert!(
        done_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .is_ok(),
        "write hung"
    );
}

#[test]
fn read_while_write_guard_dropped_by_value() {
    let writer = AsLockHandle::new(0);
    let reader = writer.clone();
    let done = &std::sync::atomic::AtomicBool::new(false);
    thread::scope(|s| {
        s.spawn(move || {
            for _ in 0..20 {
                // By value, so the guard's fields stay live until `drop`
                // returns, after its swap has let readers onto the table.
                drop(writer.write());
            }
            done.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        while !done.load(std::sync::atomic::Ordering::Relaxed) {
            assert_eq!(*reader.read(), 0);
        }
    });
}
