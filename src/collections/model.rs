//! Checks a table's write guard methods against the table's own methods,
//! called directly on a copy of it, the model. A test must give every write
//! guard method an op, since the check can't tell that one is missing.

use crate::{WriteGuard, sync, unsync};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::{RngSeed, TestRunner};
use std::fmt::Debug;
use std::hash::{BuildHasher, RandomState};
use std::ops::{Deref, Range};

/// Elements and values, few enough that updates often collide.
pub(crate) const ELEMENT: Range<i32> = 0..8;
/// Keys and set elements: few enough that updates often collide, and more
/// than `SIZE`, so that a map or set of any size can be generated.
pub(crate) const KEY: Range<u8> = 0..16;
/// Indices, lengths and capacities. Indices wrap into the table's bounds.
pub(crate) const SIZE: Range<usize> = 0..8;
/// Write guards per case.
const ROUNDS: Range<usize> = 1..8;
/// Ops per write guard.
const OPS_PER_ROUND: Range<usize> = 0..8;

/// Either flavor's write guard.
pub(crate) trait Guard<T>: WriteGuard<Table = T> + Deref<Target = T> {}

impl<T, G: WriteGuard<Table = T> + Deref<Target = T>> Guard<T> for G {}

/// Either flavor's lock.
pub(crate) trait Lock<T> {
    fn read(&self) -> impl Deref<Target = T>;
    fn write(&self) -> impl Guard<T>;
}

impl<T> Lock<T> for unsync::AsLockHandle<T> {
    fn read(&self) -> impl Deref<Target = T> {
        unsync::AsLockHandle::read(self)
    }

    fn write(&self) -> impl Guard<T> {
        unsync::AsLockHandle::write(self)
    }
}

impl<T> Lock<T> for sync::AsLock<T> {
    fn read(&self) -> impl Deref<Target = T> {
        sync::AsLock::read(self)
    }

    fn write(&self) -> impl Guard<T> {
        sync::AsLock::write(self)
    }
}

/// A table that the check can compare with its model.
pub(crate) trait Table: Clone + Debug {
    /// Asserts that the table matches the model as far as a reader could tell.
    fn assert_matches(&self, model: &Self);
}

/// An update, applied both through a write guard and to the model, asserting
/// that the two return the same.
pub(crate) trait Op<T>: Debug {
    fn apply(self, guard: &mut impl Guard<T>, model: &mut T);
}

/// Checks the lock that `new` makes on random initial tables and rounds of
/// random ops, as proptest does, but with a seed that a failure prints, so
/// that `PROPTEST_RNG_SEED=<seed>` reruns it.
pub(crate) fn check<T: Table, L: Lock<T>, O: Op<T>>(
    new: fn(T) -> L,
    initial: impl Strategy<Value = T>,
    op: impl Strategy<Value = O>,
) {
    let mut config = ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    let seed = match config.rng_seed {
        RngSeed::Fixed(seed) => seed,
        RngSeed::Random => RandomState::new().hash_one(()),
    };
    config.rng_seed = RngSeed::Fixed(seed);
    let cases = (initial, vec(vec(op, OPS_PER_ROUND), ROUNDS));
    let result = TestRunner::new(config).run(&cases, |(initial, rounds)| {
        apply_rounds(new, &initial, rounds);
        Ok(())
    });
    if let Err(error) = result {
        panic!("{error}\nrerun with PROPTEST_RNG_SEED={seed}");
    }
}

/// Applies each round of ops through one write guard, and to the model. Each
/// table must match the model after every round: the one the guard updated
/// once the guard is dropped, and the other once the next write guard has
/// replayed the round on it. The guard's table must also match after each op.
fn apply_rounds<T: Table, L: Lock<T>, O: Op<T>>(new: fn(T) -> L, initial: &T, rounds: Vec<Vec<O>>) {
    // The model is a clone, as the tables are, so that all three start in the
    // same state, down to what `==` ignores, such as capacity or iteration
    // order.
    let lock = new(initial.clone());
    let mut model = initial.clone();
    for round in rounds {
        let mut guard = lock.write();
        guard.assert_matches(&model);
        for op in round {
            op.apply(&mut guard, &mut model);
            guard.assert_matches(&model);
        }
        drop(guard); // Drop wguard so rguard sees updated tables.
        lock.read().assert_matches(&model);
    }
    lock.write().assert_matches(&model);
}
