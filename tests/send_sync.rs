//! Compile-time checks that the public types are `Send`/`Sync` only when it is
//! sound for them to be. These mirror the std types they stand in for:
//! - `sync::AsLock<T>` behaves like `RwLock<T>`: `Send` if `T: Send`, `Sync`
//!   if `T: Send + Sync`.
//! - `unsync::AsLockHandle<T>` behaves like `Arc<RwLock<T>>`, minus `Sync`:
//!   `Send` if `T: Send + Sync`, never `Sync`.
//!
//! The tables are held behind `AtomicPtr`, which is `Send + Sync` for any `T`,
//! so without explicit markers these bounds silently disappear.

use active_standby::{sync, unsync};
use static_assertions::{assert_impl_all, assert_not_impl_any};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::MutexGuard;

// `Cell` is `Send` but not `Sync`, `MutexGuard` is `Sync` but not `Send`, and
// `Rc` is neither.
type SendNotSync = Cell<i32>;
type SyncNotSend = MutexGuard<'static, i32>;
type Neither = Rc<i32>;

// sync::AsLock and the generated collections built on it.
assert_impl_all!(sync::AsLock<i32>: Send, Sync);
assert_impl_all!(sync::AsLock<SendNotSync>: Send);
assert_not_impl_any!(sync::AsLock<SendNotSync>: Sync);
assert_not_impl_any!(sync::AsLock<SyncNotSend>: Send, Sync);
assert_not_impl_any!(sync::AsLock<Neither>: Send, Sync);

assert_impl_all!(sync::collections::AsVec<i32>: Send, Sync);
assert_not_impl_any!(sync::collections::AsVec<SendNotSync>: Sync);
assert_not_impl_any!(sync::collections::AsVec<Neither>: Send, Sync);
assert_not_impl_any!(sync::collections::AsHashMap<i32, Neither>: Send, Sync);

// unsync::AsLockHandle and the generated collections built on it.
assert_impl_all!(unsync::AsLockHandle<i32>: Send);
assert_not_impl_any!(unsync::AsLockHandle<i32>: Sync);
assert_not_impl_any!(unsync::AsLockHandle<SendNotSync>: Send, Sync);
assert_not_impl_any!(unsync::AsLockHandle<SyncNotSend>: Send, Sync);
assert_not_impl_any!(unsync::AsLockHandle<Neither>: Send, Sync);

assert_impl_all!(unsync::collections::AsVecHandle<i32>: Send);
assert_not_impl_any!(unsync::collections::AsVecHandle<i32>: Sync);
assert_not_impl_any!(unsync::collections::AsVecHandle<SendNotSync>: Send);
assert_not_impl_any!(unsync::collections::AsHashMapHandle<i32, Neither>: Send);

// sync::AsLockReadGuard behaves like `&T` (as does unsync::AsLockReadGuard):
// `Send` and `Sync` if `T: Sync`. Dropping it on another thread is fine since it
// decrements the exact counter it incremented.
assert_impl_all!(sync::AsLockReadGuard<'static, i32>: Send, Sync);
assert_impl_all!(sync::AsLockReadGuard<'static, SyncNotSend>: Send, Sync);
assert_not_impl_any!(sync::AsLockReadGuard<'static, SendNotSync>: Send, Sync);
assert_not_impl_any!(sync::AsLockReadGuard<'static, Neither>: Send, Sync);
assert_impl_all!(unsync::AsLockReadGuard<'static, i32>: Send, Sync);

// The generated unsync loom models send read guards to other threads, but not
// write guards, since they can't be. If this changes, they need an op that
// does.
assert_not_impl_any!(unsync::AsLockWriteGuard<'static, i32>: Send);
