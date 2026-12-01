// If there are errors you need additional flags to use checkpointing (see
// docs). Example of what I did:
//
//      $ RUST_BACKTRACE=full RUSTFLAGS='--cfg loom' cargo +nightly test --test="loom" --features="loom/checkpoint" -- --nocapture

#[cfg(loom)]
#[cfg(test)]
mod loom_tests {
    use active_standby::sync::AsLock;
    use active_standby::UpdateTables;
    use loom::sync::Arc;
    use loom::thread;
    use std::mem::ManuallyDrop;

    /// Leaks its value if dropped while panicking. Every lock handle a model
    /// moves into a spawned thread goes in one: once a model fails, dropping
    /// them can panic again (on loom primitives used outside the execution, or
    /// on a mutex the failure poisoned), which aborts the process before the
    /// failure is reported.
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

    // Generated models for unsync: loom explores every interleaving of every
    // program in a scope. A guard never outlives the op that took it, since a
    // thread waiting on its own guard deadlocks by design (see
    // `AsLockHandle::write` and `clone`), so any failure is a bug in the lock.
    // Loom still explores guards that span other threads' ops, by preempting a
    // thread between taking a guard and dropping it. The exception is setup's
    // held guards: only one write follows them, since a second would wait on
    // them, and main drops them once the other threads start.
    mod unsync_generated {
        use super::{AddOne, LeakOnPanic};
        use active_standby::loom_coverage;
        use active_standby::unsync::AsLockHandle;
        use loom::thread;
        use proptest::prelude::*;
        use std::time::Duration;

        /// Something a thread does with its own handle.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Op {
            /// Takes a guard, checks the value, and drops it.
            Read,
            /// Takes a write guard, adds one, and drops it.
            Write,
            /// Replaces the handle with a clone of it: registers a new reader,
            /// then drops the old one.
            Reclone,
            /// Moves the handle to a new thread, which does the rest of this
            /// thread's ops. Joins that thread.
            MoveHandle,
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
                let helpers = self.concurrent_ops().filter(|&op| op == Op::MoveHandle);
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

        /// Any handle may be moved into a thread, or dropped while its thread
        /// unwinds from a failure.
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

            fn run(mut self, ops: &[Op]) -> Thread {
                for (i, &op) in ops.iter().enumerate() {
                    match op {
                        Op::Read => {
                            let value = *self.handle.read();
                            self.check(value);
                        }
                        Op::Write => {
                            let mut wg = self.handle.write();
                            wg.update_tables(AddOne {});
                            let value = *wg;
                            drop(wg);
                            self.check(value);
                        }
                        Op::Reclone => self.handle = self.handle.clone(),
                        Op::MoveHandle => {
                            let rest = ops[i + 1..].to_vec();
                            return thread::spawn(move || self.run(&rest)).join().unwrap();
                        }
                    }
                }
                self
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
                    Thread { handle, floor, max }.run(&ops);
                }));
            }

            drop(held);
            drop(extra_handles);
            let main = Thread { handle, floor, max }.run(&program.main);
            for join in joins {
                join.join().unwrap();
            }

            assert_eq!(*main.handle.read(), max);
            // Swap, so that readers see the other table.
            drop(main.handle.write());
            assert_eq!(*main.handle.read(), max, "the tables diverged");
        }

        /// Runs `program` under loom, printing it if it fails. Past
        /// `max_duration`, loom stops exploring and passes.
        /// `LOOM_MAX_PREEMPTIONS` and `LOOM_MAX_DURATION` are ignored: each tier
        /// sets its own bounds.
        fn check(program: &Program, preemption_bound: usize, max_duration: Option<Duration>) {
            let mut builder = loom::model::Builder::new();
            builder.preemption_bound = Some(preemption_bound);
            builder.max_duration = max_duration;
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
            /// Counting the threads `MoveHandle` starts. At most loom's limit of 5.
            max_threads: usize,
            /// Between all threads.
            max_ops: usize,
            ops: &'static [Op],
            preemption_bound: usize,
        }

        /// The smallest scope that takes every path and kills every unsync
        /// mutant (`tests/loom_mutants.sh`).
        const FAST: Scope = Scope {
            max_threads: 2,
            max_ops: 3,
            ops: &[Op::Read, Op::Write, Op::Reclone],
            preemption_bound: 1,
        };

        /// A margin over `FAST`.
        const FULL: Scope = Scope {
            max_threads: 3,
            max_ops: 5,
            ops: &[Op::Read, Op::Write, Op::Reclone, Op::MoveHandle],
            preemption_bound: 2,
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
            // At most two other threads, since loom's time grows steeply with
            // each. They are interchangeable, so take each unordered set once.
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

        /// Set to `index/count` to run only every `count`th program, from the
        /// `index`th (counting from 1), so that copies of a test can split its
        /// programs (see `tests/loom_parallel.sh`).
        const SHARD: &str = "LOOM_EXHAUSTIVE_SHARD";

        fn shard() -> Option<(usize, usize)> {
            let shard = std::env::var(SHARD).ok()?;
            let parsed = shard
                .split_once('/')
                .and_then(|(index, count)| Some((index.parse().ok()?, count.parse().ok()?)));
            match parsed {
                Some((index, count)) if (1..=count).contains(&index) => Some((index, count)),
                _ => panic!("{SHARD} must be index/count, with 1 <= index <= count: {shard}"),
            }
        }

        /// Runs every program in `scope`, or this copy's share of them
        /// (`SHARD`). If it ran them all, fails if together they miss a path
        /// `loom_coverage` counts.
        fn exhaustive(scope: &Scope) {
            let (shard_index, shard_count) = shard().unwrap_or((1, 1));
            let programs: Vec<_> = programs(scope)
                .into_iter()
                .skip(shard_index - 1)
                .step_by(shard_count)
                .collect();
            let start = std::time::Instant::now();
            loom_coverage::reset();
            for program in &programs {
                check(program, scope.preemption_bound, None);
            }
            let counts = loom_coverage::take();
            eprintln!("{} programs in {:?}", programs.len(), start.elapsed());
            if shard_count > 1 {
                return;
            }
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

        #[test]
        #[ignore = "takes several minutes, the nightly workflow runs it"]
        fn exhaustive_full() {
            exhaustive(&FULL);
        }

        // `sampled_large`: random programs from a scope too big to run
        // exhaustively. LARGE_MAX_THREADS counts main and the threads ops
        // start. A case that runs out of LARGE_MAX_DURATION fails, having
        // explored only some of its schedules.
        const LARGE_PREEMPTION_BOUND: usize = 3;
        const LARGE_MAX_DURATION: Duration = Duration::from_hours(2);
        const LARGE_MAX_THREADS: usize = 4;
        const LARGE_MAX_OPS: usize = 8;
        const LARGE_MAX_OPS_PER_THREAD: usize = 4;

        fn op() -> impl Strategy<Value = Op> {
            prop_oneof![
                4 => Just(Op::Read),
                4 => Just(Op::Write),
                1 => Just(Op::Reclone),
                1 => Just(Op::MoveHandle),
            ]
        }

        /// Turns the ops that start a thread into `Read`s once
        /// `LARGE_MAX_THREADS` is reached.
        fn fit_thread_limit(mut program: Program) -> Program {
            let mut helpers_left = LARGE_MAX_THREADS - 1 - program.spawned.len();
            let ops = program
                .main
                .iter_mut()
                .chain(program.spawned.iter_mut().flatten());
            for op in ops {
                if *op == Op::MoveHandle {
                    if helpers_left == 0 {
                        *op = Op::Read;
                    } else {
                        helpers_left -= 1;
                    }
                }
            }
            program
        }

        fn program() -> impl Strategy<Value = Program> {
            let main = prop::collection::vec(op(), 0..=LARGE_MAX_OPS_PER_THREAD);
            let thread = prop::collection::vec(op(), 1..=LARGE_MAX_OPS_PER_THREAD);
            let spawned = prop::collection::vec(thread, 1..LARGE_MAX_THREADS);
            (0..=2usize, main, spawned)
                .prop_map(|(held_guards, main, spawned)| {
                    fit_thread_limit(Program {
                        held_guards,
                        main,
                        spawned,
                    })
                })
                .prop_filter("too many ops", |program| {
                    program.concurrent_ops().count() <= LARGE_MAX_OPS
                })
                .prop_filter("nothing to race", Program::is_interesting)
        }

        /// Proptest's config from the `PROPTEST_*` environment variables, with
        /// smaller defaults for the case count and shrink time.
        fn config() -> ProptestConfig {
            let mut config = ProptestConfig {
                failure_persistence: None,
                ..ProptestConfig::default()
            };
            if std::env::var_os("PROPTEST_CASES").is_none() {
                config.cases = 10;
            }
            // Each shrink step reruns loom, for up to LARGE_MAX_DURATION.
            if std::env::var_os("PROPTEST_MAX_SHRINK_TIME").is_none() {
                config.max_shrink_time = 10 * 60 * 1000;
            }
            config
        }

        proptest! {
            #![proptest_config(config())]
            #[test]
            #[ignore = "a case can take minutes, the nightly workflow runs it"]
            fn sampled_large(program in program()) {
                let start = std::time::Instant::now();
                check(&program, LARGE_PREEMPTION_BOUND, Some(LARGE_MAX_DURATION));
                assert!(
                    start.elapsed() < LARGE_MAX_DURATION,
                    "not complete at {LARGE_PREEMPTION_BOUND} preemptions in \
                     {LARGE_MAX_DURATION:?}, so the scope is too big"
                );
            }
        }
    }
}
