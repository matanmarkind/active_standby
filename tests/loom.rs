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

    /// Leaks its value if dropped while panicking. Every lock handle or guard a
    /// model moves into a spawned thread goes in one: once a model fails,
    /// dropping them can panic again (on loom primitives used outside the
    /// execution, or on a mutex the failure poisoned), which aborts the process
    /// before the failure is reported.
    #[derive(Clone)]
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

    // Generated models for unsync: loom explores every interleaving of every
    // program in a scope. A guard never outlives the op that took it, since a
    // thread waiting on its own guard deadlocks by design (see
    // `AsLockHandle::write`), so any failure is a bug in the lock. Loom still
    // explores guards that span other threads' ops, by preempting a thread
    // between taking a guard and dropping it. The exceptions are a `ReadSent`
    // guard, held by a thread that only drops it, and setup's held guards:
    // only one write follows them, since a second would wait on them, and main
    // drops them once the other threads start.
    mod unsync_generated {
        use super::{AddOne, LeakOnPanic};
        use active_standby::loom_coverage;
        use active_standby::unsync::{AsLockHandle, AsLockReadGuard};
        use loom::thread;

        /// Something a thread does with its own handle.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Op {
            /// Takes a guard, checks the value, and drops it.
            Read,
            /// Takes a write guard, adds one, and drops it.
            Write,
            /// Takes a guard and hands it to a new thread, which drops it.
            /// Until this thread joins it, when it finishes, this thread's
            /// reads may panic as not reentrant, which is allowed.
            ReadSent,
        }

        #[derive(Clone, Debug)]
        struct Program {
            /// Read guards main takes, each through its own handle, and holds
            /// across a write until the other threads start. This leaves them on
            /// the standby table without spending a preemption.
            held_guards: usize,
            main: Vec<Op>,
            /// Each other thread's ops. Its handle is cloned before setup.
            spawned: Vec<Vec<Op>>,
        }

        impl Program {
            fn concurrent_ops(&self) -> impl Iterator<Item = Op> + '_ {
                self.main
                    .iter()
                    .chain(self.spawned.iter().flatten())
                    .copied()
            }

            fn num_threads(&self) -> usize {
                let helpers = self.concurrent_ops().filter(|&op| op == Op::ReadSent);
                1 + self.spawned.len() + helpers.count()
            }

            fn total_updates(&self) -> i32 {
                let setup = usize::from(self.held_guards > 0);
                let concurrent = self.concurrent_ops().filter(|&op| op == Op::Write).count();
                i32::try_from(setup + concurrent).unwrap()
            }

            /// Whether there is anything to race: a write once the threads
            /// start, and some other thread doing something at the same time.
            /// Main dropping its held guards counts as doing something.
            fn is_interesting(&self) -> bool {
                let main_active = !self.main.is_empty() || self.held_guards > 0;
                let threads = usize::from(main_active) + self.spawned.len();
                self.concurrent_ops().any(|op| op == Op::Write) && threads >= 2
            }
        }

        /// Main's handle too, since main drops it while unwinding from a failure.
        type Handle = LeakOnPanic<AsLockHandle<i32>>;

        /// A thread's handle, and what it has seen, to check its reads.
        struct Thread {
            handle: Handle,
            /// Reads never go back: once a reader sees an update it keeps
            /// seeing it, and a thread sees its own writes.
            floor: i32,
            /// Reads never see more updates than the program makes.
            max: i32,
        }

        impl Thread {
            fn check(&mut self, value: i32) {
                assert!(
                    (self.floor..=self.max).contains(&value),
                    "read {value}, expected {}..={}",
                    self.floor,
                    self.max
                );
                self.floor = value;
            }

            fn run(&mut self, ops: &[Op]) {
                let mut sent = vec![];
                for &op in ops {
                    match op {
                        Op::Read => {
                            let value = read(&self.handle, !sent.is_empty()).map(|guard| *guard);
                            if let Some(value) = value {
                                self.check(value);
                            }
                        }
                        Op::Write => {
                            let mut wg = self.handle.write();
                            wg.update_tables(AddOne {});
                            let value = *wg;
                            drop(wg);
                            self.check(value);
                        }
                        Op::ReadSent => {
                            let Some(guard) = read(&self.handle, !sent.is_empty()) else {
                                continue;
                            };
                            // SAFETY: The guard borrows `self.handle`, which
                            // outlives it: the thread it is sent to drops it,
                            // and is joined before this function returns. If
                            // this thread unwinds first, `LeakOnPanic` leaks
                            // the handle.
                            let guard = unsafe {
                                std::mem::transmute::<
                                    AsLockReadGuard<'_, i32>,
                                    AsLockReadGuard<'static, i32>,
                                >(guard)
                            };
                            self.check(*guard);
                            let guard = LeakOnPanic::new(guard);
                            sent.push(thread::spawn(move || drop(guard)));
                        }
                    }
                }
                for reader in sent {
                    reader.join().unwrap();
                }
            }
        }

        std::thread_local! {
            /// Set while `read` may panic as not reentrant, so that the panic
            /// hook doesn't print the panic it allows. Loom runs every model
            /// thread on this OS thread, so this can also hide another model
            /// thread's message, though not its failure.
            static ALLOW_REENTRANT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }

        const NOT_REENTRANT: &str = "Reader is not reentrant";

        /// Takes a guard, or, if `sent_out`, returns `None` when the read
        /// panics as not reentrant, since this thread may not yet see the sent
        /// guard's drop.
        fn read(handle: &Handle, sent_out: bool) -> Option<AsLockReadGuard<'_, i32>> {
            static QUIET_HOOK: std::sync::Once = std::sync::Once::new();
            if !sent_out {
                return Some(handle.read());
            }
            // Loom only reorders an access with the last one to the same
            // atomic, which for a sent guard's store on drop is the drop's own
            // load, so it would never run the drop before this read. Yielding
            // makes it run the other threads first.
            thread::yield_now();
            QUIET_HOOK.call_once(|| {
                let hook = std::panic::take_hook();
                let quiet_hook = move |info: &std::panic::PanicHookInfo| {
                    if !(ALLOW_REENTRANT.get() && info.to_string().contains(NOT_REENTRANT)) {
                        hook(info);
                    }
                };
                std::panic::set_hook(Box::new(quiet_hook));
            });
            ALLOW_REENTRANT.set(true);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle.read()));
            ALLOW_REENTRANT.set(false);
            match result {
                Ok(guard) => Some(guard),
                Err(panic) => {
                    let message = panic.downcast_ref::<String>();
                    if message.is_some_and(|message| message.contains(NOT_REENTRANT)) {
                        None
                    } else {
                        std::panic::resume_unwind(panic)
                    }
                }
            }
        }

        fn run(program: &Program) {
            let max = program.total_updates();
            let handle = Handle::new(AsLockHandle::from_identical(0, 0));
            let spawned_handles: Vec<_> = program.spawned.iter().map(|_| handle.clone()).collect();
            let extra_handles: Vec<_> = (1..program.held_guards).map(|_| handle.clone()).collect();
            let held: Vec<_> = std::iter::once(&handle)
                .chain(&extra_handles)
                .take(program.held_guards)
                .map(|holder| holder.read())
                .collect();
            if !held.is_empty() {
                handle.write().update_tables(AddOne {});
            }
            let floor = i32::from(!held.is_empty());

            let mut joins = vec![];
            for (ops, handle) in program.spawned.iter().cloned().zip(spawned_handles) {
                joins.push(thread::spawn(move || {
                    let mut thread = Thread { handle, floor, max };
                    thread.run(&ops);
                }));
            }

            drop(held);
            drop(extra_handles);
            let mut main = Thread { handle, floor, max };
            main.run(&program.main);
            for join in joins {
                join.join().unwrap();
            }

            assert_eq!(*main.handle.read(), max);
            // Swap, so that readers see the other table.
            drop(main.handle.write());
            assert_eq!(*main.handle.read(), max, "the tables diverged");
        }

        /// Runs `program` under loom, printing it if it fails.
        /// `LOOM_MAX_PREEMPTIONS` is ignored: each scope sets its own bound.
        fn check(program: &Program, preemption_bound: usize) {
            let mut builder = loom::model::Builder::new();
            builder.preemption_bound = Some(preemption_bound);
            let model = program.clone();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                builder.check(move || run(&model));
            }));
            if let Err(panic) = result {
                eprintln!("failing program, at {preemption_bound} preemptions: {program:#?}");
                std::panic::resume_unwind(panic);
            }
        }

        /// The programs an exhaustive run covers, and the bound it runs them
        /// at.
        struct Scope {
            /// Main, the spawned threads, and the ones ops start. At most
            /// loom's limit of 5.
            max_threads: usize,
            /// Between all threads.
            max_ops: usize,
            ops: &'static [Op],
            preemption_bound: usize,
        }

        const FAST: Scope = Scope {
            max_threads: 3,
            max_ops: 4,
            ops: &[Op::Read, Op::Write, Op::ReadSent],
            preemption_bound: 1,
        };

        /// Every sequence of `ops` of at most `max_len` ops.
        fn sequences(ops: &[Op], max_len: usize) -> Vec<Vec<Op>> {
            let mut all = vec![vec![]];
            let mut last: Vec<Vec<Op>> = vec![vec![]];
            for _ in 0..max_len {
                let mut next = vec![];
                for seq in &last {
                    for &op in ops {
                        let mut seq = seq.clone();
                        seq.push(op);
                        next.push(seq);
                    }
                }
                all.extend(next.iter().cloned());
                last = next;
            }
            all
        }

        fn programs(scope: &Scope) -> Vec<Program> {
            let seqs = sequences(scope.ops, scope.max_ops);
            let nonempty: Vec<_> = seqs.iter().filter(|seq| !seq.is_empty()).collect();
            // At most two other threads, since loom's time grows about 8x per
            // thread. They are interchangeable, so take each unordered set once.
            let mut spawned_sets: Vec<Vec<Vec<Op>>> = vec![vec![]];
            for (i, &a) in nonempty.iter().enumerate() {
                spawned_sets.push(vec![a.clone()]);
                for &b in &nonempty[i..] {
                    if a.len() + b.len() <= scope.max_ops {
                        spawned_sets.push(vec![a.clone(), b.clone()]);
                    }
                }
            }

            let mut programs = vec![];
            for held_guards in 0..=2 {
                for main in &seqs {
                    for spawned in &spawned_sets {
                        let len = main.len() + spawned.iter().map(Vec::len).sum::<usize>();
                        if len > scope.max_ops {
                            continue;
                        }
                        let program = Program {
                            held_guards,
                            main: main.clone(),
                            spawned: spawned.clone(),
                        };
                        if program.is_interesting() && program.num_threads() <= scope.max_threads {
                            programs.push(program);
                        }
                    }
                }
            }
            programs
        }

        /// Runs every program in `scope`, and fails if together they miss a
        /// path `loom_coverage` counts.
        fn exhaustive(scope: &Scope) {
            let programs = programs(scope);
            let start = std::time::Instant::now();
            loom_coverage::reset();
            for program in &programs {
                check(program, scope.preemption_bound);
            }
            let counts = loom_coverage::take();
            eprintln!("{} programs in {:?}", programs.len(), start.elapsed());
            for (event, count) in &counts {
                eprintln!("{count:>12}  {event:?}");
            }
            let missed: Vec<_> = counts.iter().filter(|(_, count)| *count == 0).collect();
            assert!(missed.is_empty(), "no program took these paths: {missed:?}");
        }

        #[test]
        fn exhaustive_fast() {
            exhaustive(&FAST);
        }
    }
}
