//! A library for high concurrency reads.
//!
//! This library is named after the 2 (identical) tables that are held internally:
//! - Active - the table that all Readers view. It is never write locked, so
//!   readers never face contention.
//! - Standby - the table that writers mutate. A writer should face minimal
//!   contention retrieving this table since Readers move to the Active table
//!   whenever calling `.read()`.
//!
//! Users of this crate face 2 choices:
//! 1. Unsync vs Sync - we recommend using Sync for ergonomics. Unsync offers
//!    stricter guarantees on performance, but, as shown in benchmarks, the
//!    difference in practice is tiny.
//! 2. Primitives vs Collections - The crate offers prebuilt collections (e.g.
//!    `AsVec`) for common data types. Alternatively you can wrap any data using
//!    the primitives (and generate macros) yourself.
//!
//! The cost of minimizing contention is:
//! 1. Memory - There are 2 copies of the data, so that one will always be free.
//! 2. CPU - The writer must apply all updates twice, once to each table. Lock
//!    contention for the writer should be less than with a plain `RwLock` due to
//!    Readers using the `active_table`.
//!
//! Below is a sampling from running the benchmarks. For more detail see
//! [benches/README.md](https://github.com/matanmarkind/active_standby/blob/main/benches/README.md).
//!
//! Read:
//!
//! | N readers | unsync   | sync     | `left-right` | `parking_lot::RwLock` |
//! |-----------|----------|----------|--------------|-----------------------|
//! | 2         | 50–52 ns | 59–64 ns | 52–57 ns     | 0.99–1.1 µs           |
//! | 14        | 49–51 ns | 60–64 ns | 52–55 ns     | 2–2.1 µs              |
//!
//! Write:
//!
//! | N readers | unsync     | sync       | `left-right` | `parking_lot::RwLock` |
//! |-----------|------------|------------|--------------|-----------------------|
//! | 2         | 432–515 ns | 255–334 ns | 324–345 ns   | 4.3–4.9 µs            |
//! | 14        | 1.8–2 µs   | 551–595 ns | 0.58–1.5 µs  | 21–23 µs              |
//!
//! ### Example
//!
//! ```rust
//! use active_standby::sync::AsLock;
//! use std::sync::Arc;
//! use std::thread;
//!
//! let table = Arc::new(AsLock::new(vec![1]));
//! let table2 = Arc::clone(&table);
//!
//! let reader = thread::spawn(move || {
//!     while *table2.read() != vec![1, 2] {
//!         thread::yield_now();
//!     }
//! });
//!
//! table.write().update_tables_closure(|table| table.push(2));
//! reader.join().unwrap();
//! ```
//!
//! For unsync, see the example on [`unsync::AsLockHandle`]. For collections,
//! see [`sync::collections`] and [`unsync::collections`], and to build your own,
//! [`generate_sync_aslock!`] or [`generate_unsync_aslockhandle!`], with
//! [`forward_to_tables!`].
//!
//! ## Testing code that uses `active_standby`
//!
//! Debug builds panic, instead of deadlocking, when a thread would wait on a
//! read guard only it could drop, so run your own tests in debug too (see
//! the `# Deadlocks` docs of [`sync::AsLock::write`],
//! [`unsync::AsLockHandle::write`] and [`unsync::AsLockHandle`]'s `clone`).
//! Locking a lock whose write guard the thread already holds panics in every
//! build.
//!
//! Built with `--cfg loom`, `active_standby` is instrumented for
//! [loom](https://crates.io/crates/loom), so a loom model of your code also
//! explores `active_standby`'s own synchronization. In that build, use it only
//! inside `loom::model`, and depend on loom 0.7, the version `active_standby`
//! uses, so that both share one loom.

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
    ///
    /// # Example
    ///
    /// ```
    /// use active_standby::unsync::collections::AsVecHandle;
    /// use std::thread;
    ///
    /// let table = AsVecHandle::default();
    /// let table2 = table.clone();
    ///
    /// let reader = thread::spawn(move || {
    ///     while *table2.read() != vec![1] {
    ///         thread::yield_now();
    ///     }
    /// });
    ///
    /// table.write().push(1);
    /// reader.join().unwrap();
    /// ```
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

pub mod sync {
    /// Premade structs which wrap standard collection in the active standby
    /// model. This allows for the API to match `RwLock<T>` while under the hood
    /// the active standby model works its magic. `AsLockReadGuard` is generic
    /// since only writes require a special API for `active_standby`.
    ///
    /// # Example
    ///
    /// ```
    /// use active_standby::sync::collections::AsVec;
    /// use std::sync::Arc;
    /// use std::thread;
    ///
    /// let table = Arc::new(AsVec::default());
    /// let table2 = Arc::clone(&table);
    ///
    /// let reader = thread::spawn(move || {
    ///     while *table2.read() != vec![1] {
    ///         thread::yield_now();
    ///     }
    /// });
    ///
    /// table.write().push(1);
    /// reader.join().unwrap();
    /// ```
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
