//! A library for high concurrency reads.
//!
//! This library is named after the 2 (identical) tables that are held internally:
//! - Active - this is the table that all Readers view. This table will never be
//!   write locked, so readers never face contention.
//! - Standby - this is the table that writers mutate. A writer should face
//!   minimal contention retrieving this table since Readers move to the Active
//!   table whenever calling `.read()`.
//!
//! There are 2 ways to use this crate:
//! 1. Direct interaction with `AsLock`/`AsLockHandle`. This is more flexible
//!    since users can pass in any struct they want and mutate it however they
//!    choose. All updates though, will need to be done by passing a function
//!    instead of via mutable methods (`UpdateTables` trait).
//! 2. Using collections which are built out of the primitives but which provide an
//!    API similar to `RwLock<T>`; writers can directly call to methods without
//!    having to provide a mutator function.
//!
//! Use the [`sync`] module. Its `AsLock` is `Sync` and is meant to feel like a
//! `RwLock`: put it in an `Arc` (or a `static`) and call `read()` from
//! anywhere. Reads never block on a writer, and scale with the number of
//! cores, since readers announce themselves on a per-thread, cache padded
//! shard of the reader count (one shard per core by default, see
//! `AsLock::with_shards`). You cannot gain direct write access to the
//! underlying table, due to the need to keep the two tables identical.
//!
//! The crate also has an [`unsync`] module, whose `AsLockHandle` needs a
//! separate handle per thread/task (it is `Send` but not `Sync`, hence the
//! name) and whose reads are not reentrant. In exchange it makes stronger
//! promises, such as wait-free reads. See
//! [benches/README.md](https://github.com/matanmarkind/active_standby/blob/main/benches/README.md#why-keep-unsync)
//! for when it's worth it. Before 3.0.0, unsync was named lockless.
//!
//! The cost of minimizing contention is:
//! 1. Memory - Internally there are 2 copies of the underlying type the user
//!    created. This is needed to allow there to always be a table that Readers can
//!    access without contention.
//! 2. CPU - The writer must apply all updates twice, once to each table. Lock
//!    contention for the writer should be less than with a plain `RwLock` due to
//!    Readers using the `active_table`, so it's possible that write times themselves
//!    will drop.
//!
//! ### Example
//! Example of the 3 usage patterns: build your own wrapper, use prebuilt
//! collections, and use the primitives. Each of these can also be done with
//! unsync.
//! ```rust
//! use std::thread::sleep;
//! use std::time::Duration;
//! use std::sync::Arc;
//!
//! // Create wrapper class so that users can interact with the active_standby
//! // struct via a RwLock-like interface. See the implementation of the
//! // collections for more examples.
//! mod wrapper {
//!     use active_standby::UpdateTables;
//!
//!     active_standby::generate_sync_aslock!(i32);
//!
//!     struct AddOne {}
//!
//!     impl<'a> UpdateTables<'a, i32, ()> for AddOne {
//!         fn apply_first(&mut self, table: &'a mut i32) {
//!             *table = *table + 1;
//!         }
//!         fn apply_second(mut self, table: &mut i32) {
//!             self.apply_first(table);
//!         }
//!     }
//!
//!     // Client's must implement the mutable interface that they want to
//!     // offer users. Non mutable functions are automatic via Deref.
//!     impl<'w> AsLockWriteGuard<'w> {
//!         pub fn add_one(&mut self) {
//!             self.guard.update_tables(AddOne {})
//!         }
//!     }
//! }
//!
//! pub fn run_wrapper() {
//!     let table = Arc::new(wrapper::AsLock::new(0));
//!     let table2 = Arc::clone(&table);
//!
//!     let handle = std::thread::spawn(move || {
//!         while *table2.read() != 1 {
//!             sleep(Duration::from_micros(100));
//!         }
//!     });
//!
//!     table.write().add_one();
//!     handle.join();
//! }
//!
//! // Use a premade collection which wraps `AsLock<Vec<T>>`, to provide an
//! // interface akin to `RwLock<Vec<T>>`.
//! pub fn run_collection() {
//!     use active_standby::sync::collections::AsVec;
//!
//!     let table = Arc::new(AsVec::default());
//!     let table2 = Arc::clone(&table);
//!
//!     let handle = std::thread::spawn(move || {
//!         while *table2.read() != vec![1] {
//!             sleep(Duration::from_micros(100));
//!         }
//!     });
//!
//!     table.write().push(1);
//!     handle.join();
//! }
//!
//! // Use the raw AsLock interface to update the underlying data.
//! pub fn run_primitive() {
//!     use active_standby::sync::AsLock;
//!
//!     // If the entries in your table are large, you may want to hold only
//!     // 1 copy shared by both tables. This is safe so long as you never
//!     // mutate the shared data; only remove and replace it in the table.
//!     let table = Arc::new(AsLock::new(vec![Arc::new(1)]));
//!     let table2 = Arc::clone(&table);
//!
//!     let handle = std::thread::spawn(move || {
//!         while *table2.read() != vec![Arc::new(2)] {
//!             sleep(Duration::from_micros(100));
//!         }
//!     });
//!
//!     table.write().update_tables_closure(|table| {
//!         // Update the entry in the table, not the shared value behind the
//!         // Arc.
//!         table[0] = Arc::new(2);
//!     });
//!     handle.join();
//! }
//!
//! fn main() {
//!     run_wrapper();
//!     run_collection();
//!     run_primitive();
//! }
//! ```
//!
//! ## Testing code that uses `active_standby`
//!
//! ### Debug builds
//!
//! Debug builds panic, instead of deadlocking, when a thread would wait on a
//! read guard only it could drop (see the `# Deadlocks` docs of
//! [`sync::AsLock::write`], [`unsync::AsLockHandle::write`] and
//! [`unsync::AsLockHandle`]'s `clone`). So running your own tests in debug
//! turns these deadlocks into panics at the call that would hang. Locking a
//! lock whose write guard the thread already holds panics in every build.
//!
//! ### Loom
//!
//! Build your [loom](https://crates.io/crates/loom) tests with `--cfg loom`
//! (e.g. `RUSTFLAGS="--cfg loom" cargo test --release`), and `active_standby`
//! builds on loom's atomics, `Arc`, mutexes and thread locals, and tracks every
//! access to its two tables, so in that build, use it only inside
//! `loom::model`. A loom model of your code then also explores
//! `active_standby`'s own synchronization, and loom reports a race if a reader
//! and the writer could use the same table at once. Depend on loom 0.7, the
//! version `active_standby` uses, so that both share one loom. Under loom, a
//! thread blocked on the write lock doesn't notice that the lock's holder waits
//! on its read guard.

mod macros;
pub(crate) mod types;

mod collections;
mod primitives;

pub use crate::types::UpdateTables;

#[cfg(any(loom, miri))]
#[doc(hidden)]
pub mod coverage;

pub mod unsync {

    /// Premade structs which wrap standard collection in the active standby
    /// model. This allows for the API to match `RwLock<T>` while under the hood
    /// the active standby model works its magic. `AsLockReadGuard` is generic
    /// since only writes require a special API for `active_standby`.
    pub mod collections {
        // Inline the re-export to make rustdocs more readable.
        #[doc(inline)]
        pub use crate::collections::btreemap::unsync::{
            AsLockHandle as AsBTreeMapHandle, AsLockWriteGuard as AsBTreeMapWriteGuard,
        };
        #[doc(inline)]
        pub use crate::collections::btreeset::unsync::{
            AsLockHandle as AsBTreeSetHandle, AsLockWriteGuard as AsBTreeSetWriteGuard,
        };
        #[doc(inline)]
        pub use crate::collections::hashmap::unsync::{
            AsLockHandle as AsHashMapHandle, AsLockWriteGuard as AsHashMapWriteGuard,
        };
        #[doc(inline)]
        pub use crate::collections::hashset::unsync::{
            AsLockHandle as AsHashSetHandle, AsLockWriteGuard as AsHashSetWriteGuard,
        };
        #[doc(inline)]
        pub use crate::collections::vec::unsync::{
            AsLockHandle as AsVecHandle, AsLockWriteGuard as AsVecWriteGuard,
        };
    }
    pub use crate::primitives::unsync::{AsLockHandle, AsLockReadGuard, AsLockWriteGuard};
}

/// Renamed to `unsync` in 3.0.0. Both flavors' reads are lock free, so the
/// flavors are now named by how they are shared: an `unsync` handle per
/// thread/task, or one `sync` lock shared by all.
// Deprecated aliases rather than `pub use crate::unsync::*`: rustc doesn't
// warn about paths through a deprecated module, only about deprecated items.
#[deprecated(since = "3.0.0", note = "renamed to `unsync`")]
pub mod lockless {
    #[deprecated(since = "3.0.0", note = "renamed to `unsync::AsLockHandle`")]
    pub type AsLockHandle<T> = crate::unsync::AsLockHandle<T>;
    #[deprecated(since = "3.0.0", note = "renamed to `unsync::AsLockReadGuard`")]
    pub type AsLockReadGuard<'r, T> = crate::unsync::AsLockReadGuard<'r, T>;
    #[deprecated(since = "3.0.0", note = "renamed to `unsync::AsLockWriteGuard`")]
    pub type AsLockWriteGuard<'w, T> = crate::unsync::AsLockWriteGuard<'w, T>;

    pub mod collections {
        #[deprecated(
            since = "3.0.0",
            note = "renamed to `unsync::collections::AsBTreeMapHandle`"
        )]
        pub type AsBTreeMapHandle<K, V> = crate::unsync::collections::AsBTreeMapHandle<K, V>;
        #[deprecated(
            since = "3.0.0",
            note = "renamed to `unsync::collections::AsBTreeMapWriteGuard`"
        )]
        pub type AsBTreeMapWriteGuard<'w, K, V> =
            crate::unsync::collections::AsBTreeMapWriteGuard<'w, K, V>;
        #[deprecated(
            since = "3.0.0",
            note = "renamed to `unsync::collections::AsBTreeSetHandle`"
        )]
        pub type AsBTreeSetHandle<T> = crate::unsync::collections::AsBTreeSetHandle<T>;
        #[deprecated(
            since = "3.0.0",
            note = "renamed to `unsync::collections::AsBTreeSetWriteGuard`"
        )]
        pub type AsBTreeSetWriteGuard<'w, T> =
            crate::unsync::collections::AsBTreeSetWriteGuard<'w, T>;
        #[deprecated(
            since = "3.0.0",
            note = "renamed to `unsync::collections::AsHashMapHandle`"
        )]
        pub type AsHashMapHandle<K, V> = crate::unsync::collections::AsHashMapHandle<K, V>;
        #[deprecated(
            since = "3.0.0",
            note = "renamed to `unsync::collections::AsHashMapWriteGuard`"
        )]
        pub type AsHashMapWriteGuard<'w, K, V> =
            crate::unsync::collections::AsHashMapWriteGuard<'w, K, V>;
        #[deprecated(
            since = "3.0.0",
            note = "renamed to `unsync::collections::AsHashSetHandle`"
        )]
        pub type AsHashSetHandle<T> = crate::unsync::collections::AsHashSetHandle<T>;
        #[deprecated(
            since = "3.0.0",
            note = "renamed to `unsync::collections::AsHashSetWriteGuard`"
        )]
        pub type AsHashSetWriteGuard<'w, T> =
            crate::unsync::collections::AsHashSetWriteGuard<'w, T>;
        #[deprecated(
            since = "3.0.0",
            note = "renamed to `unsync::collections::AsVecHandle`"
        )]
        pub type AsVecHandle<T> = crate::unsync::collections::AsVecHandle<T>;
        #[deprecated(
            since = "3.0.0",
            note = "renamed to `unsync::collections::AsVecWriteGuard`"
        )]
        pub type AsVecWriteGuard<'w, T> = crate::unsync::collections::AsVecWriteGuard<'w, T>;
    }
}

pub mod sync {
    /// Premade structs which wrap standard collection in the active standby
    /// model. This allows for the API to match `RwLock<T>` while under the hood
    /// the active standby model works its magic. `AsLockReadGuard` is generic
    /// since only writes require a special API for `active_standby`.
    pub mod collections {
        // Inline the re-export to make rustdocs more readable.
        #[doc(inline)]
        pub use crate::collections::btreemap::sync::{
            AsLock as AsBTreeMap, AsLockWriteGuard as AsBTreeMapWriteGuard,
        };
        #[doc(inline)]
        pub use crate::collections::btreeset::sync::{
            AsLock as AsBTreeSet, AsLockWriteGuard as AsBTreeSetWriteGuard,
        };
        #[doc(inline)]
        pub use crate::collections::hashmap::sync::{
            AsLock as AsHashMap, AsLockWriteGuard as AsHashMapWriteGuard,
        };
        #[doc(inline)]
        pub use crate::collections::hashset::sync::{
            AsLock as AsHashSet, AsLockWriteGuard as AsHashSetWriteGuard,
        };
        #[doc(inline)]
        pub use crate::collections::vec::sync::{
            AsLock as AsVec, AsLockWriteGuard as AsVecWriteGuard,
        };
    }
    pub use crate::primitives::sync::{AsLock, AsLockReadGuard, AsLockWriteGuard};
}
