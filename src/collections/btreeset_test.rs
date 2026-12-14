use super::*;
use crate::collections::model::*;
use proptest::collection::btree_set;
use proptest::prelude::*;
use proptest::strategy::Union;

#[derive(Clone, Debug)]
enum BTreeSetOp {
    Insert(u8),
    Replace(u8),
    Clear,
    Remove(u8),
    Take(u8),
    Append(BTreeSet<u8>),
    Retain,
}

impl Op<BTreeSet<u8>> for BTreeSetOp {
    fn apply(self, guard: &mut impl Guard<BTreeSet<u8>>, model: &mut BTreeSet<u8>) {
        match self {
            BTreeSetOp::Insert(element) => assert_eq!(guard.insert(element), model.insert(element)),
            BTreeSetOp::Replace(element) => {
                assert_eq!(guard.replace(element), model.replace(element));
            }
            BTreeSetOp::Clear => {
                guard.clear();
                model.clear();
            }
            BTreeSetOp::Remove(element) => {
                assert_eq!(guard.remove(element), model.remove(&element));
            }
            BTreeSetOp::Take(element) => assert_eq!(guard.take(element), model.take(&element)),
            BTreeSetOp::Append(mut model_other) => {
                let mut guard_other = model_other.clone();
                guard.append(&mut guard_other);
                model.append(&mut model_other);
                assert_eq!(guard_other, model_other);
            }
            BTreeSetOp::Retain => {
                guard.retain(|element| element % 2 == 0);
                model.retain(|element| element % 2 == 0);
            }
        }
    }
}

/// `BTreeSet`'s `==` compares the elements in the order readers iterate in,
/// and a `BTreeSet` has no capacity, so `==` covers all a reader could tell.
impl Table for BTreeSet<u8> {
    fn assert_matches(&self, model: &Self) {
        assert_eq!(self, model);
    }
}

fn op() -> impl Strategy<Value = BTreeSetOp> {
    Union::new([
        KEY.prop_map(BTreeSetOp::Insert).boxed(),
        KEY.prop_map(BTreeSetOp::Replace).boxed(),
        Just(BTreeSetOp::Clear).boxed(),
        KEY.prop_map(BTreeSetOp::Remove).boxed(),
        KEY.prop_map(BTreeSetOp::Take).boxed(),
        btree_set(KEY, SIZE).prop_map(BTreeSetOp::Append).boxed(),
        Just(BTreeSetOp::Retain).boxed(),
    ])
}

#[test]
fn unsync_matches_model() {
    check(unsync::AsLockHandle::new, btree_set(KEY, SIZE), op());
}

#[test]
fn sync_matches_model() {
    check(sync::AsLock::new, btree_set(KEY, SIZE), op());
}
