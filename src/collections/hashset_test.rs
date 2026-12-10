use super::*;
use crate::collections::model::*;
use proptest::collection::hash_set;
use proptest::prelude::*;
use proptest::strategy::Union;

#[derive(Clone, Debug)]
enum HashSetOp {
    Clear,
    ShrinkToFit,
    Reserve(usize),
    Insert(u8),
    Replace(u8),
    Remove(u8),
    Take(u8),
    Retain,
    Drain,
}

impl Op<HashSet<u8>> for HashSetOp {
    fn apply(&self, guard: &mut impl Guard<HashSet<u8>>, model: &mut HashSet<u8>) {
        match *self {
            HashSetOp::Clear => {
                guard.clear();
                model.clear();
            }
            HashSetOp::ShrinkToFit => {
                guard.shrink_to_fit();
                model.shrink_to_fit();
            }
            HashSetOp::Reserve(additional) => {
                guard.reserve(additional);
                model.reserve(additional);
            }
            HashSetOp::Insert(element) => assert_eq!(guard.insert(element), model.insert(element)),
            HashSetOp::Replace(element) => {
                assert_eq!(guard.replace(element), model.replace(element));
            }
            HashSetOp::Remove(element) => assert_eq!(guard.remove(element), model.remove(&element)),
            HashSetOp::Take(element) => assert_eq!(guard.take(element), model.take(&element)),
            HashSetOp::Retain => {
                guard.retain(|element| element % 2 == 0);
                model.retain(|element| element % 2 == 0);
            }
            HashSetOp::Drain => assert_eq!(
                guard.drain().collect::<Vec<_>>(),
                model.drain().collect::<Vec<_>>()
            ),
        }
    }
}

fn op() -> impl Strategy<Value = HashSetOp> {
    Union::new([
        Just(HashSetOp::Clear).boxed(),
        Just(HashSetOp::ShrinkToFit).boxed(),
        SIZE.prop_map(HashSetOp::Reserve).boxed(),
        KEY.prop_map(HashSetOp::Insert).boxed(),
        KEY.prop_map(HashSetOp::Replace).boxed(),
        KEY.prop_map(HashSetOp::Remove).boxed(),
        KEY.prop_map(HashSetOp::Take).boxed(),
        Just(HashSetOp::Retain).boxed(),
        Just(HashSetOp::Drain).boxed(),
    ])
}

/// The same elements, iterated in the same order, and the same capacity.
/// `HashSet`'s `==` ignores order, so the elements are compared as lists.
impl Table for HashSet<u8> {
    fn assert_matches(&self, model: &Self) {
        assert_eq!(
            self.iter().collect::<Vec<_>>(),
            model.iter().collect::<Vec<_>>()
        );
        assert_eq!(self.capacity(), model.capacity(), "capacity");
    }
}

#[test]
fn unsync_matches_model() {
    check(unsync::AsLockHandle::new, hash_set(KEY, SIZE), op());
}

#[test]
fn sync_matches_model() {
    check(sync::AsLock::new, hash_set(KEY, SIZE), op());
}
