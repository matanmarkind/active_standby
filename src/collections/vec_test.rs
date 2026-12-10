use super::*;
use crate::collections::model::*;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::strategy::Union;

#[derive(Clone, Debug)]
enum VecOp {
    Push(i32),
    Append(Vec<i32>),
    Insert(usize, i32),
    Clear,
    Pop,
    Reverse,
    Reserve(usize),
    ReserveExact(usize),
    ShrinkToFit,
    ShrinkTo(usize),
    Truncate(usize),
    SwapRemove(usize),
    Remove(usize),
    ExtendFromWithin(usize, usize),
    Retain,
    ResizeWith(usize),
    DedupByKey,
    DedupBy,
    SortBy,
    Sort,
    SortUnstable,
    Dedup,
    Drain(usize, usize),
}

impl Op<Vec<i32>> for VecOp {
    fn apply(&self, guard: &mut impl Guard<Vec<i32>>, model: &mut Vec<i32>) {
        let len = model.len();
        let index = |i: usize| i % (len + 1);
        let range = |a: usize, b: usize| index(a).min(index(b))..index(a).max(index(b));
        match self.clone() {
            VecOp::Push(element) => {
                guard.push(element);
                model.push(element);
            }
            VecOp::Append(mut model_other) => {
                let mut guard_other = model_other.clone();
                guard.append(&mut guard_other);
                model.append(&mut model_other);
                assert_eq!(guard_other, model_other);
            }
            VecOp::Insert(i, element) => {
                guard.insert(index(i), element);
                model.insert(index(i), element);
            }
            VecOp::Clear => {
                guard.clear();
                model.clear();
            }
            VecOp::Pop => assert_eq!(guard.pop(), model.pop()),
            VecOp::Reverse => {
                guard.reverse();
                model.reverse();
            }
            VecOp::Reserve(additional) => {
                guard.reserve(additional);
                model.reserve(additional);
            }
            VecOp::ReserveExact(additional) => {
                guard.reserve_exact(additional);
                model.reserve_exact(additional);
            }
            VecOp::ShrinkToFit => {
                guard.shrink_to_fit();
                model.shrink_to_fit();
            }
            VecOp::ShrinkTo(min_capacity) => {
                guard.shrink_to(min_capacity);
                model.shrink_to(min_capacity);
            }
            VecOp::Truncate(new_len) => {
                guard.truncate(new_len);
                model.truncate(new_len);
            }
            VecOp::SwapRemove(_) | VecOp::Remove(_) if len == 0 => {}
            VecOp::SwapRemove(i) => {
                assert_eq!(guard.swap_remove(i % len), model.swap_remove(i % len));
            }
            VecOp::Remove(i) => assert_eq!(guard.remove(i % len), model.remove(i % len)),
            VecOp::ExtendFromWithin(a, b) => {
                guard.extend_from_within(range(a, b));
                model.extend_from_within(range(a, b));
            }
            VecOp::Retain => {
                guard.retain(|element| element % 2 == 0);
                model.retain(|element| element % 2 == 0);
            }
            VecOp::ResizeWith(new_len) => {
                guard.resize_with(new_len, counter());
                model.resize_with(new_len, counter());
            }
            VecOp::DedupByKey => {
                guard.dedup_by_key(|element| *element / 2);
                model.dedup_by_key(|element| *element / 2);
            }
            VecOp::DedupBy => {
                guard.dedup_by(|a, b| *a / 2 == *b / 2);
                model.dedup_by(|a, b| *a / 2 == *b / 2);
            }
            VecOp::SortBy => {
                guard.sort_by(|a, b| b.cmp(a));
                model.sort_by(|a, b| b.cmp(a));
            }
            VecOp::Sort => {
                guard.sort();
                #[expect(clippy::stable_sort_primitive, reason = "the model mirrors the guard")]
                model.sort();
            }
            VecOp::SortUnstable => {
                guard.sort_unstable();
                model.sort_unstable();
            }
            VecOp::Dedup => {
                guard.dedup();
                model.dedup();
            }
            VecOp::Drain(a, b) => assert_eq!(
                guard.drain(range(a, b)).collect::<Vec<_>>(),
                model.drain(range(a, b)).collect::<Vec<_>>()
            ),
        }
    }
}

/// Counts up from 1, so that each table's copy of the closure must start from
/// the same state for the tables to match.
fn counter() -> impl FnMut() -> i32 + Clone + Send + 'static {
    let mut next = 0;
    move || {
        next += 1;
        next
    }
}

fn op() -> impl Strategy<Value = VecOp> {
    Union::new([
        ELEMENT.prop_map(VecOp::Push).boxed(),
        vec(ELEMENT, SIZE).prop_map(VecOp::Append).boxed(),
        (SIZE, ELEMENT)
            .prop_map(|(i, element)| VecOp::Insert(i, element))
            .boxed(),
        Just(VecOp::Clear).boxed(),
        Just(VecOp::Pop).boxed(),
        Just(VecOp::Reverse).boxed(),
        SIZE.prop_map(VecOp::Reserve).boxed(),
        SIZE.prop_map(VecOp::ReserveExact).boxed(),
        Just(VecOp::ShrinkToFit).boxed(),
        SIZE.prop_map(VecOp::ShrinkTo).boxed(),
        SIZE.prop_map(VecOp::Truncate).boxed(),
        SIZE.prop_map(VecOp::SwapRemove).boxed(),
        SIZE.prop_map(VecOp::Remove).boxed(),
        (SIZE, SIZE)
            .prop_map(|(a, b)| VecOp::ExtendFromWithin(a, b))
            .boxed(),
        Just(VecOp::Retain).boxed(),
        SIZE.prop_map(VecOp::ResizeWith).boxed(),
        Just(VecOp::DedupByKey).boxed(),
        Just(VecOp::DedupBy).boxed(),
        Just(VecOp::SortBy).boxed(),
        Just(VecOp::Sort).boxed(),
        Just(VecOp::SortUnstable).boxed(),
        Just(VecOp::Dedup).boxed(),
        (SIZE, SIZE).prop_map(|(a, b)| VecOp::Drain(a, b)).boxed(),
    ])
}

/// The same elements in the same order, and the same capacity.
impl Table for Vec<i32> {
    fn assert_matches(&self, model: &Self) {
        assert_eq!(self, model);
        assert_eq!(self.capacity(), model.capacity(), "capacity");
    }
}

#[test]
fn unsync_matches_model() {
    check(unsync::AsLockHandle::new, vec(ELEMENT, SIZE), op());
}

#[test]
fn sync_matches_model() {
    check(sync::AsLock::new, vec(ELEMENT, SIZE), op());
}
