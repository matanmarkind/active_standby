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
//! | N readers | unsync   | sync      | `left-right` | `parking_lot::RwLock` |
//! |-----------|----------|-----------|--------------|-----------------------|
//! | 2         | 31–45 ns | 40–58 ns  | 37–50 ns     | 735–815 ns            |
//! | 14        | 54–88 ns | 74–100 ns | 71–105 ns    | 2–3.2 µs              |
//!
//! Write:
//!
//! | N readers | unsync     | sync        | `left-right` | `parking_lot::RwLock` |
//! |-----------|------------|-------------|--------------|-----------------------|
//! | 2         | 149–184 ns | 134–159 ns  | 155–379 ns   | 2.4–2.6 µs            |
//! | 14        | 0.8–2.3 µs | 0.54–5.1 µs | 1–2 µs       | 24–120 µs             |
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
//! [`generate_sync_aslock!`] and [`generate_unsync_aslockhandle!`].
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
