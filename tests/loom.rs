// If there are errors you need additional flags to use checkpointing (see
// docs). Example of what I did:
//
//      $ RUST_BACKTRACE=full cargo loom --features loom/checkpoint -- --nocapture

#![cfg(loom)]

// Generated models. See tests/README.md for what a program may do, and why
// these ops are enough.

mod programs;

use active_standby::coverage::{self, Event};
use programs::*;
use proptest::prelude::*;
use proptest::strategy::Union;
use std::time::Duration;

/// Runs `program` under loom, printing it if it fails. Past `max_duration`,
/// loom stops exploring and passes. `LOOM_MAX_PREEMPTIONS` and
/// `LOOM_MAX_DURATION` are ignored: each tier sets its own bounds.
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

/// Runs every program in `scope`, or this copy's share of them (`SHARD`). If
/// it ran them all, fails if together they miss one of `events`.
fn exhaustive(scope: &Scope, events: &[Event]) {
    let (shard_index, shard_count) = shard().unwrap_or((1, 1));
    let programs: Vec<_> = programs(scope)
        .into_iter()
        .skip(shard_index - 1)
        .step_by(shard_count)
        .collect();
    let start = std::time::Instant::now();
    coverage::reset();
    for program in &programs {
        check(program, scope.preemption_bound, None);
    }
    let counts = coverage::take(events);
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

// `sampled_large`: random programs from a scope too big to run exhaustively.
// LARGE_MAX_THREADS counts main and the threads ops start. A case that runs
// out of LARGE_MAX_DURATION fails, having explored only some of its
// schedules.
const LARGE_PREEMPTION_BOUND: usize = 3;
const LARGE_MAX_DURATION: Duration = Duration::from_hours(2);
const LARGE_MAX_THREADS: usize = 4;
const LARGE_MAX_OPS: usize = 8;
const LARGE_MAX_OPS_PER_THREAD: usize = 4;

/// Turns the ops that start a thread into `Read`s once `LARGE_MAX_THREADS`
/// is reached.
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

/// Programs on one of `primitives`, drawing each op by its weight in `ops`.
fn program(
    primitives: &'static [Primitive],
    ops: &'static [(u32, Op)],
) -> impl Strategy<Value = Program> {
    let weighted: Vec<_> = ops.iter().map(|&(weight, op)| (weight, Just(op))).collect();
    let op = Union::new_weighted(weighted);
    let primitive = prop::sample::select(primitives);
    let main = prop::collection::vec(op.clone(), 0..=LARGE_MAX_OPS_PER_THREAD);
    let thread = prop::collection::vec(op, 1..=LARGE_MAX_OPS_PER_THREAD);
    let spawned = prop::collection::vec(thread, 1..LARGE_MAX_THREADS);
    (primitive, main, spawned)
        .prop_map(|(primitive, main, spawned)| {
            fit_thread_limit(Program {
                primitive,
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

fn check_large(program: &Program) {
    let start = std::time::Instant::now();
    check(program, LARGE_PREEMPTION_BOUND, Some(LARGE_MAX_DURATION));
    assert!(
        start.elapsed() < LARGE_MAX_DURATION,
        "not complete at {LARGE_PREEMPTION_BOUND} preemptions in \
         {LARGE_MAX_DURATION:?}, so the scope is too big"
    );
}

mod sync {
    use super::*;

    /// One step past `SYNC_FAST` in each dimension.
    const FULL: Scope = Scope {
        primitives: &[Primitive::Sync(1), Primitive::Sync(2), Primitive::Sync(4)],
        max_threads: 3,
        max_ops: 4,
        ops: &[Op::Read, Op::Write, Op::ReadAcrossSwap],
        preemption_bound: 3,
    };

    const LARGE_PRIMITIVES: &[Primitive] =
        &[Primitive::Sync(1), Primitive::Sync(2), Primitive::Sync(4)];
    const LARGE_OPS: &[(u32, Op)] = &[(4, Op::Read), (2, Op::Write), (2, Op::ReadAcrossSwap)];

    #[test]
    fn exhaustive_fast() {
        exhaustive(&SYNC_FAST, coverage::SYNC);
    }

    #[test]
    #[ignore = "too slow to run every time, CI runs it with tests/loom_parallel.sh"]
    fn exhaustive_full() {
        exhaustive(&FULL, coverage::SYNC);
    }

    proptest! {
        #![proptest_config(config())]
        #[test]
        #[ignore = "a case can take minutes, the nightly workflow runs it"]
        fn sampled_large(program in program(LARGE_PRIMITIVES, LARGE_OPS)) {
            check_large(&program);
        }
    }
}

mod unsync {
    use super::*;

    /// One step past `UNSYNC_FAST` in each dimension.
    const FULL: Scope = Scope {
        primitives: &[Primitive::Unsync],
        max_threads: 3,
        max_ops: 4,
        ops: &[
            Op::Read,
            Op::Write,
            Op::Reclone,
            Op::MoveHandle,
            Op::ReadAcrossSwap,
        ],
        preemption_bound: 2,
    };

    const LARGE_PRIMITIVES: &[Primitive] = &[Primitive::Unsync];
    const LARGE_OPS: &[(u32, Op)] = &[
        (4, Op::Read),
        (2, Op::Write),
        (2, Op::ReadAcrossSwap),
        (1, Op::Reclone),
        (1, Op::MoveHandle),
    ];

    #[test]
    fn exhaustive_fast() {
        exhaustive(&UNSYNC_FAST, coverage::UNSYNC);
    }

    #[test]
    #[ignore = "too slow to run every time, CI runs it with tests/loom_parallel.sh"]
    fn exhaustive_full() {
        exhaustive(&FULL, coverage::UNSYNC);
    }

    proptest! {
        #![proptest_config(config())]
        #[test]
        #[ignore = "a case can take minutes, the nightly workflow runs it"]
        fn sampled_large(program in program(LARGE_PRIMITIVES, LARGE_OPS)) {
            check_large(&program);
        }
    }
}
