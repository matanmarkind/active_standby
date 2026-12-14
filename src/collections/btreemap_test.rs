use super::*;
use crate::collections::model::*;
use proptest::collection::btree_map;
use proptest::prelude::*;
use proptest::strategy::Union;

#[derive(Clone, Debug)]
enum BTreeMapOp {
    Insert(u8, i32),
    Clear,
    Remove(u8),
    RemoveEntry(u8),
    Append(BTreeMap<u8, i32>),
    Retain,
}

impl Op<BTreeMap<u8, i32>> for BTreeMapOp {
    fn apply(self, guard: &mut impl Guard<BTreeMap<u8, i32>>, model: &mut BTreeMap<u8, i32>) {
        match self {
            BTreeMapOp::Insert(key, value) => {
                assert_eq!(guard.insert(key, value), model.insert(key, value));
            }
            BTreeMapOp::Clear => {
                guard.clear();
                model.clear();
            }
            BTreeMapOp::Remove(key) => assert_eq!(guard.remove(key), model.remove(&key)),
            BTreeMapOp::RemoveEntry(key) => {
                assert_eq!(guard.remove_entry(key), model.remove_entry(&key));
            }
            BTreeMapOp::Append(mut model_other) => {
                let mut guard_other = model_other.clone();
                guard.append(&mut guard_other);
                model.append(&mut model_other);
                assert_eq!(guard_other, model_other);
            }
            BTreeMapOp::Retain => {
                guard.retain(retain_entry);
                model.retain(retain_entry);
            }
        }
    }
}

/// `BTreeMap`'s `==` compares the entries in the order readers iterate in, and
/// a `BTreeMap` has no capacity, so `==` covers all a reader could tell.
impl Table for BTreeMap<u8, i32> {
    fn assert_matches(&self, model: &Self) {
        assert_eq!(self, model);
    }
}

/// Changes each value as well as filtering, so that the change must reach
/// both tables.
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "`retain` passes keys by reference"
)]
fn retain_entry(_key: &u8, value: &mut i32) -> bool {
    *value += 1;
    *value % 2 == 0
}

fn op() -> impl Strategy<Value = BTreeMapOp> {
    Union::new([
        (KEY, ELEMENT)
            .prop_map(|(key, value)| BTreeMapOp::Insert(key, value))
            .boxed(),
        Just(BTreeMapOp::Clear).boxed(),
        KEY.prop_map(BTreeMapOp::Remove).boxed(),
        KEY.prop_map(BTreeMapOp::RemoveEntry).boxed(),
        btree_map(KEY, ELEMENT, SIZE)
            .prop_map(BTreeMapOp::Append)
            .boxed(),
        Just(BTreeMapOp::Retain).boxed(),
    ])
}

#[test]
fn unsync_matches_model() {
    check(
        unsync::AsLockHandle::new,
        btree_map(KEY, ELEMENT, SIZE),
        op(),
    );
}

#[test]
fn sync_matches_model() {
    check(sync::AsLock::new, btree_map(KEY, ELEMENT, SIZE), op());
}
