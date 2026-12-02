use super::*;
use std::thread;

struct PushVec<T> {
    value: T,
}
impl<'a, T> UpdateTables<'a, Vec<T>, ()> for PushVec<T>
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

#[test]
fn one_write_guard() {
    // TODO: Have a multithreaded test for this.
    let writer = AsLock::<Vec<i32>>::default();
    let _wg = writer.write();
    // let wg2 = writer.write();
}

#[test]
fn reentry_under_write_guard_panics() {
    let aslock = AsLock::<Vec<i32>>::default();
    let _wg = aslock.write();
    assert_eq!(panic_message(|| drop(aslock.write())), REENTRANT);
    assert_eq!(panic_message(|| drop(format!("{aslock:?}"))), REENTRANT);
}

#[test]
#[cfg(debug_assertions)]
fn write_under_stale_read_guard_panics() {
    let aslock = AsLock::<i32>::default();
    let _rg = aslock.read();
    // Swaps the tables, leaving `_rg` on the standby table.
    drop(aslock.write());
    assert_eq!(panic_message(|| drop(aslock.write())), STALE_READ_GUARD);
    assert_eq!(
        panic_message(|| drop(format!("{aslock:?}"))),
        STALE_READ_GUARD
    );
}

#[test]
#[cfg(debug_assertions)]
fn waiting_for_a_write_that_waits_on_this_thread_panics() {
    let aslock = AsLock::<i32>::default();
    let rg = aslock.read();
    // Swaps the tables, leaving `rg` on the standby table.
    drop(aslock.write());
    thread::scope(|s| {
        s.spawn(|| drop(aslock.write()));
        while aslock.waiting_on.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            thread::yield_now();
        }
        assert_eq!(panic_message(|| drop(aslock.write())), STALE_READ_GUARD);
        drop(rg);
    });
}

#[test]
fn publish_update() {
    let aslock = Arc::new(AsLock::<Vec<i32>>::default());
    assert_eq!(aslock.read().len(), 0);

    {
        let mut wg = aslock.write();
        wg.update_tables(PushVec { value: 2 });
        assert_eq!(wg.len(), 1);
        {
            // Perform check in another thread to avoid potential deadlock
            // (calling both read and write on aslock at the same time).
            let aslock = Arc::clone(&aslock);
            assert!(thread::spawn(move || {
                assert_eq!(aslock.read().len(), 0);
            })
            .join()
            .is_ok());
        }
    }

    // When the write guard is dropped it publishes the changes to the readers.
    assert_eq!(*aslock.read(), vec![2]);
}

#[test]
fn update_tables_closure() {
    let aslock = Arc::new(AsLock::<Vec<i32>>::default());
    assert_eq!(aslock.read().len(), 0);

    {
        let mut wg = aslock.write();
        wg.update_tables_closure(|vec| vec.push(2));
        assert_eq!(wg.len(), 1);
        {
            // Perform check in another thread to avoid potential deadlock
            // (calling both read and write on aslock at the same time).
            let aslock = Arc::clone(&aslock);
            assert!(thread::spawn(move || {
                assert_eq!(aslock.read().len(), 0);
            })
            .join()
            .is_ok());
        }
    }

    // When the write guard is dropped it publishes the changes to the readers.
    assert_eq!(*aslock.read(), vec![2]);
}

#[test]
fn multi_apply() {
    let aslock = AsLock::<Vec<i32>>::default();
    {
        let mut wg = aslock.write();
        wg.update_tables(PushVec { value: 2 });
        wg.update_tables(PushVec { value: 3 });
        wg.update_tables(PushVec { value: 4 });
        wg.update_tables(PopVec {});
        wg.update_tables(PushVec { value: 5 });
    }
    assert_eq!(*aslock.read(), vec![2, 3, 5]);
}

#[test]
fn multi_publish() {
    let aslock = AsLock::<Vec<Box<i32>>>::default();
    {
        let mut wg = aslock.write();
        wg.update_tables(PushVec { value: Box::new(2) });
        wg.update_tables(PushVec { value: Box::new(3) });
        wg.update_tables(PopVec {});
        wg.update_tables(PushVec { value: Box::new(5) });
    }
    assert_eq!(*aslock.read(), vec![Box::new(2), Box::new(5)]);

    {
        let mut wg = aslock.write();
        wg.update_tables(PushVec { value: Box::new(9) });
        wg.update_tables(PushVec { value: Box::new(8) });
        wg.update_tables(PopVec {});
        wg.update_tables(PushVec { value: Box::new(7) });
    }
    assert_eq!(
        *aslock.read(),
        vec![Box::new(2), Box::new(5), Box::new(9), Box::new(7)]
    );

    {
        let mut wg = aslock.write();
        wg.update_tables(PopVec {});
    }
    assert_eq!(*aslock.read(), vec![Box::new(2), Box::new(5), Box::new(9)]);
}

#[test]
fn multi_thread() {
    let aslock = Arc::new(AsLock::<Vec<i32>>::default());
    let aslock2 = Arc::clone(&aslock);
    let handler = thread::spawn(move || {
        while *aslock2.read() != vec![2, 3, 5] {
            // Since commits oly happen when an AsLockWriteGuard is dropped
            // no reader will see this state.
            assert_ne!(*aslock2.read(), vec![2, 3, 4]);
        }

        // Show multiple readers in multiple threads.
        let aslock3 = Arc::clone(&aslock2);
        let handler = thread::spawn(move || while *aslock3.read() != vec![2, 3, 5] {});
        assert!(handler.join().is_ok());
    });

    {
        let mut wg = aslock.write();
        wg.update_tables(PushVec { value: 2 });
        wg.update_tables(PushVec { value: 3 });
        wg.update_tables(PushVec { value: 4 });
        wg.update_tables(PopVec {});
        wg.update_tables(PushVec { value: 5 });
    }

    assert!(handler.join().is_ok());
}

#[test]
fn debug_str() {
    let aslock = AsLock::<Vec<i32>>::default();
    assert_eq!(
        format!("{aslock:?}"),
        "AsLock { num_ops_to_replay: 0, standby_table: [], active_table: [] }"
    );
    {
        let mut wg = aslock.write();
        wg.update_tables(PushVec { value: 2 });
        assert_eq!(
            format!("{wg:?}"),
            "AsLockWriteGuard { num_ops_to_replay: 1, standby_table: [2] }"
        );
    }
    assert_eq!(
        format!("{aslock:?}"),
        "AsLock { num_ops_to_replay: 1, standby_table: [2], active_table: [2] }"
    );
    // The read guard is transparent in debug output, like a std/parking_lot
    // read guard: it shows only the underlying data.
    assert_eq!(format!("{:?}", aslock.read()), "[2]");
}

#[test]
fn num_shards() {
    assert_eq!(normalize_num_shards(0), 1);
    assert_eq!(normalize_num_shards(1), 1);
    assert_eq!(normalize_num_shards(3), 4);
    assert_eq!(normalize_num_shards(16), 16);
    assert_eq!(normalize_num_shards(MAX_NUM_SHARDS + 1), MAX_NUM_SHARDS);
    assert_eq!(normalize_num_shards(usize::MAX), MAX_NUM_SHARDS);

    assert_eq!(AsLock::with_shards(0, 5).num_shards(), 8);
    let default_shards = AsLock::new(0).num_shards();
    assert!(default_shards.is_power_of_two());
    assert!(default_shards >= default_num_shards());
}

#[test]
fn cache_padded() {
    // Each shard must sit on its own cache line.
    assert!(std::mem::align_of::<CachePadded<AtomicUsize>>() >= 64);
    assert_eq!(
        std::mem::size_of::<CachePadded<AtomicUsize>>(),
        std::mem::align_of::<CachePadded<AtomicUsize>>()
    );
}

#[test]
fn access_tracking_is_free_outside_loom() {
    // Loom's access tracking must not cost the real guards anything.
    assert_eq!(
        std::mem::size_of::<TrackedCell<u64>>(),
        std::mem::size_of::<u64>()
    );
    assert_eq!(
        std::mem::size_of::<TrackedRef<'_, u64>>(),
        std::mem::size_of::<&u64>()
    );
    assert_eq!(
        std::mem::size_of::<TrackedMut<'_, u64>>(),
        std::mem::size_of::<&mut u64>()
    );
}

#[test]
fn reader_count_overflow_panics() {
    let aslock = AsLock::<i32>::with_shards(1, 1);
    // Leaking enough guards to get here would take centuries on 64-bit, so
    // set the (only) shard's count directly.
    //
    // SAFETY: Tables are valid for the life of `aslock`, and only the reader
    // counters are accessed.
    let counter = &unsafe { &*aslock.active_table.0.load(Ordering::Relaxed) }.readers[0].0;

    // The last read that fits.
    counter.store(MAX_READERS_PER_SHARD, Ordering::Relaxed);
    drop(aslock.read());
    assert_eq!(counter.load(Ordering::Relaxed), MAX_READERS_PER_SHARD);

    // One more read panics instead of counting, and leaves the count as it
    // was.
    counter.store(MAX_READERS_PER_SHARD + 1, Ordering::Relaxed);
    let err =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(aslock.read()))).unwrap_err();
    assert_eq!(
        err.downcast_ref::<&str>(),
        Some(&"AsLock reader count overflow")
    );
    assert_eq!(counter.load(Ordering::Relaxed), MAX_READERS_PER_SHARD + 1);

    // Once those guards are gone, the lock works as usual: both writes
    // (which wait on each table in turn) go through.
    counter.store(0, Ordering::Relaxed);
    aslock.write().update_tables_closure(|t| *t += 1);
    aslock.write().update_tables_closure(|t| *t += 1);
    assert_eq!(*aslock.read(), 3);
}

// Every thread shares one shard: correct, just contended.
#[test]
fn single_shard_multi_thread() {
    let aslock = Arc::new(AsLock::<Vec<usize>>::with_shards(vec![], 1));
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let aslock = Arc::clone(&aslock);
            thread::spawn(move || {
                // Updates only ever push increasing values, so any table a
                // reader sees must be a prefix of 0, 1, 2, ...
                loop {
                    let rg = aslock.read();
                    assert!(rg.iter().copied().eq(0..rg.len()));
                    if rg.len() == 100 {
                        break;
                    }
                }
            })
        })
        .collect();

    for i in 0..100 {
        aslock.write().update_tables(PushVec { value: i });
    }
    for reader in readers {
        assert!(reader.join().is_ok());
    }
}

#[test]
fn nested_reads() {
    let aslock = AsLock::<i32>::new(1);
    let rg1 = aslock.read();
    let rg2 = aslock.read();
    assert_eq!(*rg1 + *rg2, 2);
    drop(rg1);
    drop(rg2);
    // Both guards released their shard, so 2 writes (which wait on each
    // table in turn) don't hang.
    aslock.write().update_tables_closure(|t| *t += 1);
    aslock.write().update_tables_closure(|t| *t += 1);
    assert_eq!(*aslock.read(), 3);
}

#[test]
fn write_waits_for_old_read_guard() {
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    let aslock = Arc::new(AsLock::<i32>::new(1));
    let rg = aslock.read();
    // The first write uses the other table, so it doesn't wait on `rg`,
    // but it swaps the tables so that `rg` now points to the standby table.
    aslock.write().update_tables_closure(|t| *t += 1);

    // Relaxed: this flag only reports progress, and the final check comes
    // after `join`, which orders the store before it.
    let wrote = Arc::new(AtomicBool::new(false));
    let writer = {
        let aslock = Arc::clone(&aslock);
        let wrote = Arc::clone(&wrote);
        thread::spawn(move || {
            aslock.write().update_tables_closure(|t| *t += 1);
            wrote.store(true, Ordering::Relaxed);
        })
    };

    thread::sleep(Duration::from_millis(50));
    assert!(!wrote.load(Ordering::Relaxed));
    // Old guard still sees the value from before the swap.
    assert_eq!(*rg, 1);
    drop(rg);

    assert!(writer.join().is_ok());
    assert!(wrote.load(Ordering::Relaxed));
    assert_eq!(*aslock.read(), 3);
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
fn assert_tables_eq<T: PartialEq + std::fmt::Debug>(aslock: &AsLock<Vec<T>>, expected: &[T]) {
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
    let aslock = AsLock::new(vec![1]);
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
        "AsLock { num_ops_to_replay: 1, poisoned: true, active_table: [1, 2] }"
    );

    // Every later write panics.
    assert!(panic_message(|| drop(aslock.write())).contains("poisoned"));
    assert!(panic_message(|| drop(aslock.write())).contains("poisoned"));
    assert_eq!(*aslock.read(), vec![1, 2]);
}

#[test]
fn panic_outside_update_does_not_poison() {
    let aslock = AsLock::new(vec![1]);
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

    let aslock = AsLock::new(vec![1]);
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
    let aslock = AsLock::new(vec![1]);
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

#[test]
fn read_while_write_guard_dropped_by_value() {
    let aslock = AsLock::new(0);
    let done = &std::sync::atomic::AtomicBool::new(false);
    thread::scope(|s| {
        s.spawn(|| {
            for _ in 0..20 {
                // By value, so the guard's fields stay live until `drop`
                // returns, after its swap has let readers onto the table.
                drop(aslock.write());
            }
            done.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        while !done.load(std::sync::atomic::Ordering::Relaxed) {
            assert_eq!(*aslock.read(), 0);
        }
    });
}
