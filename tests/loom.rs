// If there are errors you need additional flags to use checkpointing (see
// docs). Example of what I did:
//
//      $ RUST_BACKTRACE=full RUSTFLAGS='--cfg loom' cargo +nightly test --test="loom" --features="loom/checkpoint" -- --nocapture

#[cfg(loom)]
#[cfg(test)]
mod loom_tests {
    use active_standby::sync::AsLock;
    use active_standby::unsync::AsLockHandle;
    use active_standby::UpdateTables;
    use loom::sync::{Arc, Condvar, LockResult, Mutex, MutexGuard};
    use loom::thread;
    use std::mem::ManuallyDrop;

    /// Leaks its value if dropped while panicking. Everything a model moves into
    /// a spawned thread goes in one: once a model fails, dropping a lock's
    /// handles or guards can panic again (on loom primitives used outside the
    /// execution, or on a mutex the failure poisoned), which aborts the process
    /// before the failure is reported.
    struct LeakOnPanic<T>(ManuallyDrop<T>);

    impl<T> LeakOnPanic<T> {
        fn new(t: T) -> LeakOnPanic<T> {
            LeakOnPanic(ManuallyDrop::new(t))
        }
    }

    impl<T> std::ops::Deref for LeakOnPanic<T> {
        type Target = T;
        fn deref(&self) -> &T {
            &self.0
        }
    }

    impl<T> Drop for LeakOnPanic<T> {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                // SAFETY: Dropped once, here, and never used again.
                unsafe { ManuallyDrop::drop(&mut self.0) };
            }
        }
    }

    struct AddOne {}
    impl<'a> UpdateTables<'a, i32, ()> for AddOne {
        fn apply_first(&mut self, table: &'a mut i32) {
            *table += 1;
        }
        fn apply_second(mut self, table: &mut i32) {
            self.apply_first(table);
        }
    }
    struct SetZero {}
    impl UpdateTables<'_, i32, ()> for SetZero {
        fn apply_first(&mut self, table: &mut i32) {
            *table = 0;
        }
        fn apply_second(mut self, table: &mut i32) {
            self.apply_first(table);
        }
    }

    // Wait as long as `condition` is still true.
    pub fn wait_while<'a, T, F>(
        cv: &Condvar,
        mut guard: MutexGuard<'a, T>,
        mut condition: F,
    ) -> LockResult<MutexGuard<'a, T>>
    where
        F: FnMut(&mut T) -> bool,
    {
        while condition(&mut *guard) {
            guard = cv.wait(guard)?;
        }
        Ok(guard)
    }

    #[test]
    fn unsync_multi_thread() {
        // The condvars force one specific order: the reader takes a guard while
        // the writer holds its write guard, then the writer keeps writing while
        // the reader holds on. Loom doesn't need them (see
        // `unsync_concurrent_reads_and_writes`, which lets threads race).
        // Without them, loom would also explore orders where these assertions
        // don't hold.
        loom::model(|| {
            let table = AsLockHandle::<i32>::from_identical(0, 0);

            let cond_cv = Arc::new((Mutex::new(0), Condvar::new()));
            let writer_handle = {
                let cond_cv = LeakOnPanic::new(Arc::clone(&cond_cv));
                let table = LeakOnPanic::new(table.clone());

                thread::spawn(move || {
                    let (cond, cv) = &**cond_cv;

                    let mut step_num;
                    {
                        let mut wg = table.write();
                        wg.update_tables(AddOne {});

                        *cond.lock().unwrap() += 1;
                        cv.notify_all();
                        step_num = wait_while(cv, cond.lock().unwrap(), |step| *step < 2).unwrap();

                        // Write while the other thread holds the AsLockReadGuard.
                        wg.update_tables(AddOne {});

                        // Make sure to drop wg before notifying the reader.
                    }

                    *step_num += 1;
                    cv.notify_all();
                })
            };

            let (cond, cv) = &*cond_cv;
            {
                let rg;
                {
                    let mut step_num =
                        wait_while(cv, cond.lock().unwrap(), |step| *step < 1).unwrap();

                    // Grab reader while holding the AsLockWriteGuard.
                    rg = table.read();
                    assert_eq!(*rg, 0);

                    *step_num += 1;
                    cv.notify_all();
                }
                let _step_num = wait_while(cv, cond.lock().unwrap(), |step| *step < 3);
                // Retaining the old reader will retain the old value.
                assert_eq!(*rg, 0);
            }
            // Grabbing a new reader will show the newly published value.
            assert_eq!(*table.read(), 2);

            // Cannot join if there are any AsLockReadGuards alive in this thread
            // since this may deadlock.
            assert!(writer_handle.join().is_ok());
        });
    }

    // With readers and the writer spinning on shared counters, the number of
    // interleavings grows about 4x per allowed preemption and the unbounded
    // models don't finish in reasonable time. Bound them unless
    // LOOM_MAX_PREEMPTIONS is set, to allow deeper runs locally.
    const MULTI_THREAD_PREEMPTION_BOUND: usize = 5;

    fn bounded_model(f: impl Fn() + Sync + Send + 'static) {
        let mut builder = loom::model::Builder::new();
        builder
            .preemption_bound
            .get_or_insert(MULTI_THREAD_PREEMPTION_BOUND);
        builder.check(f);
    }

    fn sync_multi_thread(num_shards: usize) {
        bounded_model(move || {
            let table = Arc::new(AsLock::<i32>::with_shards(1, num_shards));
            {
                let mut wg = table.write();
                wg.update_tables(AddOne {});
            }

            let table2 = LeakOnPanic::new(Arc::clone(&table));
            let writer_handle = thread::spawn(move || {
                {
                    let mut wg = table2.write();
                    wg.update_tables(AddOne {});
                    wg.update_tables(AddOne {});
                }
                let mut wg = table2.write();
                wg.update_tables(SetZero {});
            });

            let table2 = LeakOnPanic::new(Arc::clone(&table));
            let reader_handle = thread::spawn(move || {
                assert_eq!(*table2.read() % 2, 0);
            });

            assert_eq!(*table.read() % 2, 0);

            // Cannot join if there are any AsLockReadGuards alive in this thread
            // since this may deadlock.
            assert!(writer_handle.join().is_ok());
            assert!(reader_handle.join().is_ok());

            assert_eq!(*table.read(), 0);
        });
    }

    #[test]
    fn sync_multi_thread_one_shard() {
        sync_multi_thread(1);
    }

    #[test]
    fn sync_multi_thread_two_shards() {
        sync_multi_thread(2);
    }

    // Like `sync_multi_thread`: reads race the writer, instead of being
    // sequenced with condvars as in `unsync_multi_thread`.
    #[test]
    fn unsync_concurrent_reads_and_writes() {
        bounded_model(|| {
            let table = AsLockHandle::<i32>::from_identical(1, 1);
            table.write().update_tables(AddOne {});

            let table2 = LeakOnPanic::new(table.clone());
            let writer_handle = thread::spawn(move || {
                {
                    let mut wg = table2.write();
                    wg.update_tables(AddOne {});
                    wg.update_tables(AddOne {});
                }
                table2.write().update_tables(SetZero {});
            });

            let table2 = LeakOnPanic::new(table.clone());
            let reader_handle = thread::spawn(move || {
                assert_eq!(*table2.read() % 2, 0);
            });

            assert_eq!(*table.read() % 2, 0);

            assert!(writer_handle.join().is_ok());
            assert!(reader_handle.join().is_ok());
            assert_eq!(*table.read(), 0);
        });
    }

    // A read guard that outlives a swap is left on the standby table, so the
    // next write, on another thread, must wait for it before mutating that
    // table. This is the wait that protects readers; the other models mostly
    // take short reads that the writer rarely has to wait for.
    fn sync_write_waits_for_reader(num_shards: usize) {
        bounded_model(move || {
            let table = Arc::new(AsLock::<i32>::with_shards(1, num_shards));
            let rg = table.read();
            // Updates the other table, then swaps: `rg` is now on the standby.
            table.write().update_tables(AddOne {});

            let table2 = LeakOnPanic::new(Arc::clone(&table));
            let writer_handle = thread::spawn(move || {
                table2.write().update_tables(AddOne {});
            });

            // Unchanged while the writer waits for this guard.
            assert_eq!(*rg, 1);
            drop(rg);

            assert!(writer_handle.join().is_ok());
            assert_eq!(*table.read(), 3);
        });
    }

    #[test]
    fn sync_write_waits_for_reader_one_shard() {
        sync_write_waits_for_reader(1);
    }

    #[test]
    fn sync_write_waits_for_reader_two_shards() {
        sync_write_waits_for_reader(2);
    }

    // As `sync_write_waits_for_reader`.
    #[test]
    fn unsync_write_waits_for_reader() {
        bounded_model(|| {
            let table = AsLockHandle::<i32>::from_identical(1, 1);
            let rg = table.read();
            table.write().update_tables(AddOne {});

            let table2 = LeakOnPanic::new(table.clone());
            let writer_handle = thread::spawn(move || {
                table2.write().update_tables(AddOne {});
            });

            assert_eq!(*rg, 1);
            drop(rg);

            assert!(writer_handle.join().is_ok());
            assert_eq!(*table.read(), 3);
        });
    }

    // A sync read guard is `Send`, so it may be dropped on a thread with a
    // different reader shard. It must release the shard it was taken on, or the
    // writer, which is waiting for it, would never see the guard go. Unlike the
    // unit test of the same name, the writer here waits while the guard is used
    // and dropped on the other thread, so loom also checks that the guard's reads
    // happen before the writer's mutation.
    #[test]
    fn sync_read_guard_dropped_on_other_thread() {
        bounded_model(|| {
            // Read guards borrow the lock, and loom has no scoped threads, so
            // leak it to move a guard to another thread.
            let table: &'static AsLock<i32> = Box::leak(Box::new(AsLock::with_shards(1, 2)));
            let rg = LeakOnPanic::new(table.read());
            table.write().update_tables(AddOne {});

            let reader_handle = thread::spawn(move || {
                // Read first so that this thread claims its own shard (thread
                // indices are handed out in order under loom).
                assert_eq!(*table.read(), 2);
                assert_eq!(**rg, 1);
                drop(rg);
            });

            // Waits for `rg`, wherever it is dropped.
            table.write().update_tables(AddOne {});

            assert!(reader_handle.join().is_ok());
            assert_eq!(*table.read(), 3);
        });
    }
}
