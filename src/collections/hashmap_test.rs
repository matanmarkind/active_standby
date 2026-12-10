use super::*;
use crate::collections::model::*;
use proptest::collection::hash_map;
use proptest::prelude::*;
use proptest::strategy::Union;

#[derive(Clone, Debug)]
enum HashMapOp {
    Insert(u8, i32),
    Clear,
    Remove(u8),
    RemoveEntry(u8),
    Reserve(usize),
    ShrinkToFit,
    Drain,
    Retain,
}

impl Op<HashMap<u8, i32>> for HashMapOp {
    fn apply(&self, guard: &mut impl Guard<HashMap<u8, i32>>, model: &mut HashMap<u8, i32>) {
        match *self {
            HashMapOp::Insert(key, value) => {
                assert_eq!(guard.insert(key, value), model.insert(key, value));
            }
            HashMapOp::Clear => {
                guard.clear();
                model.clear();
            }
            HashMapOp::Remove(key) => assert_eq!(guard.remove(key), model.remove(&key)),
            HashMapOp::RemoveEntry(key) => {
                assert_eq!(guard.remove_entry(key), model.remove_entry(&key));
            }
            HashMapOp::Reserve(additional) => {
                guard.reserve(additional);
                model.reserve(additional);
            }
            HashMapOp::ShrinkToFit => {
                guard.shrink_to_fit();
                model.shrink_to_fit();
            }
            HashMapOp::Drain => assert_eq!(
                guard.drain().collect::<Vec<_>>(),
                model.drain().collect::<Vec<_>>()
            ),
            HashMapOp::Retain => {
                guard.retain(retain_entry);
                model.retain(retain_entry);
            }
        }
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

fn op() -> impl Strategy<Value = HashMapOp> {
    Union::new([
        (KEY, ELEMENT)
            .prop_map(|(key, value)| HashMapOp::Insert(key, value))
            .boxed(),
        Just(HashMapOp::Clear).boxed(),
        KEY.prop_map(HashMapOp::Remove).boxed(),
        KEY.prop_map(HashMapOp::RemoveEntry).boxed(),
        SIZE.prop_map(HashMapOp::Reserve).boxed(),
        Just(HashMapOp::ShrinkToFit).boxed(),
        Just(HashMapOp::Drain).boxed(),
        Just(HashMapOp::Retain).boxed(),
    ])
}

/// The same entries, iterated in the same order, and the same capacity.
/// `HashMap`'s `==` ignores order, so the entries are compared as lists.
impl Table for HashMap<u8, i32> {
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
    check(
        unsync::AsLockHandle::new,
        hash_map(KEY, ELEMENT, SIZE),
        op(),
    );
}

#[test]
fn sync_matches_model() {
    check(sync::AsLock::new, hash_map(KEY, ELEMENT, SIZE), op());
}
